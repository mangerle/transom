//! 上下文编排器、工具输出智能截断与 Compaction 摘要治理。
//!
//! 设计原理（Why）：
//! - 远端日志或命令输出动辄数千行，若直接塞入模型上下文会迅速耗尽窗口并触发 400；
//! - 在工具返回模型前统一做 ANSI 清洗与头尾保留截断（保留开头定位与尾部报错）；
//! - 会话过长时从最近的 [`SessionEntryKind::Compaction`] 节点之后组装历史，保持 Token 可控。

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use regex::Regex;

use crate::redact::redact_secrets_for_model;
use crate::working_state::SessionWorkingState;
use rig_core::message::Message;
use rig_memory::CompactionSettings;
use transom_ai_contracts::COMPACTION_SUMMARY_PREFIX;
use transom_ai_contracts::policy::HostProtection;
use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

mod preamble;
pub use preamble::{PreambleExtra, build_system_preamble, build_system_preamble_with_extra};

/// 发给模型的单次工具输出最大字符数（保留头尾）。
pub const DEFAULT_TOOL_OUTPUT_LIMIT: usize = 8_000;

/// 历史工具记录回放给模型时的最大字符数（与实际上下文组装共用同一上限）。
pub const HISTORY_TOOL_OUTPUT_CHAR_LIMIT: usize = 1_500;

static ANSI_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("ANSI 正则表达式必须合法"));

/// 当前激活会话的目标描述（用于系统提示词注入）。
#[derive(Clone, Debug)]
pub struct SessionPromptContext {
    pub host_name: String,
    pub login: String,
    pub os_platform: String,
    pub protection: HostProtection,
}

/// 去除 ANSI 终端转义序列。
pub fn strip_ansi(raw: &str) -> Cow<'_, str> {
    ANSI_REGEX.replace_all(raw, "")
}

/// 仅对已清洗脱敏的文本做头尾保留截断（零堆分配双向定位字节边界）。
pub fn clip_head_tail(cleaned: &str, max_chars: usize) -> String {
    if max_chars < 64 || cleaned.len() <= max_chars {
        return cleaned.to_owned();
    }

    let head_len = max_chars / 3;
    let tail_len = max_chars.saturating_sub(head_len);
    let Some((head_end, _)) = cleaned.char_indices().nth(head_len) else {
        return cleaned.to_owned();
    };
    let Some((tail_start, _)) = cleaned.char_indices().rev().nth(tail_len.saturating_sub(1)) else {
        return cleaned.to_owned();
    };
    if head_end >= tail_start {
        return cleaned.to_owned();
    }
    let omitted = cleaned[head_end..tail_start].chars().count();
    if omitted == 0 {
        return cleaned.to_owned();
    }
    format!(
        "{}\n\n... [已省略中间 {omitted} 个字符，完整输出可在命令卡片中展开查看] ...\n\n{}",
        &cleaned[..head_end],
        &cleaned[tail_start..],
    )
}

/// 去除 ANSI 终端转义序列、遮蔽明文敏感凭据并将工具输出做头尾保留截断。
pub fn truncate_tool_output(raw: &str, max_chars: usize) -> String {
    let cleaned = redact_secrets_for_model(&strip_ansi(raw));
    clip_head_tail(&cleaned, max_chars)
}

pub use transom_ai_contracts::estimate_tokens;

/// 根据模型上下文窗口推导压缩策略。
///
/// 设计原理（Why）：直接沿用 rig-memory 默认策略（保留 16384 Token、保留最近约 20000 Token），
/// 但在小窗口模型上按窗口比例收紧，避免 reserve / keep 预算超过窗口本身导致永远无法切分。
pub fn compaction_settings_for_window(context_window: u32) -> CompactionSettings {
    let window = u64::from(context_window.max(1));
    let defaults = CompactionSettings::default();
    let reserve_tokens = defaults.reserve_tokens.min((window / 4).max(256));
    let keep_recent_tokens = defaults.keep_recent_tokens.min((window / 3).max(256));
    CompactionSettings {
        enabled: context_window > 0,
        reserve_tokens,
        keep_recent_tokens,
    }
}

/// 基于 rig-memory 的 `should_compact` 语义判断当前上下文是否需要压缩。
///
/// `extra_tokens` 应包含系统提示词、记忆、工具定义与当前提问占用，使触发判断不再只看历史文本。
pub fn should_compact_history(
    entries: &[&SessionEntry],
    context_window: u32,
    extra_tokens: u32,
) -> bool {
    if context_window == 0 {
        return false;
    }
    let effective = entries_since_last_compaction(entries);
    let (_, _, message_tokens) = model_messages_with_entries(&effective);
    let history_tokens = message_tokens
        .iter()
        .copied()
        .fold(0u64, |sum, tokens| sum.saturating_add(u64::from(tokens)));
    let total = history_tokens.saturating_add(u64::from(extra_tokens));
    compaction_settings_for_window(context_window).should_compact(total, u64::from(context_window))
}

/// 截取自最近一次 Compaction 节点起的有效历史记录。
pub fn entries_since_last_compaction<'a>(entries: &[&'a SessionEntry]) -> Vec<&'a SessionEntry> {
    if let Some(pos) = entries
        .iter()
        .rposition(|entry| matches!(entry.kind, SessionEntryKind::Compaction { .. }))
    {
        entries[pos..].to_vec()
    } else {
        entries.to_vec()
    }
}

/// 将单条会话记录渲染为模型可见的历史消息摘要对（不回放思考/头部/审计）。
pub(crate) fn render_history_entry(entry: &SessionEntry) -> Option<(ChatRole, String)> {
    match &entry.kind {
        SessionEntryKind::Compaction { summary, .. } => Some((
            ChatRole::Assistant,
            format!("{COMPACTION_SUMMARY_PREFIX}{summary}"),
        )),
        SessionEntryKind::Message { role, text, .. } => {
            if text.trim().is_empty() {
                None
            } else {
                Some((*role, text.clone()))
            }
        }
        SessionEntryKind::ToolRecord {
            tool_name,
            summary,
            output,
            ok,
            ..
        } => {
            let status = if *ok { "成功" } else { "失败" };
            let clipped = truncate_tool_output(output, HISTORY_TOOL_OUTPUT_CHAR_LIMIT);
            Some((
                ChatRole::Assistant,
                format!("[工具记录 {tool_name} ({status})]\n请求: {summary}\n输出:\n{clipped}"),
            ))
        }
        SessionEntryKind::Attachment { label, content } => {
            Some((ChatRole::User, format!("[附加上下文: {label}]\n{content}")))
        }
        SessionEntryKind::Reasoning { .. }
        | SessionEntryKind::Header { .. }
        | SessionEntryKind::AuditNotice { .. } => None,
    }
}

/// 将裁剪后的树状分支转换为紧凑的对话文本摘要对（供 `rig` 历史消息转换使用）。
pub fn extract_turn_pairs(entries: &[&SessionEntry]) -> Vec<(ChatRole, String)> {
    let effective = entries_since_last_compaction(entries);
    effective
        .into_iter()
        .filter_map(render_history_entry)
        .collect()
}

/// 将一组已过滤的历史记录转换为 rig `Message`，并返回消息索引到输入记录索引的映射
/// 以及每条消息按共享 CJK 感知估算器计算的 Token 数。
pub(crate) fn model_messages_with_entries(
    entries: &[&SessionEntry],
) -> (Vec<Arc<Message>>, Vec<usize>, Vec<u32>) {
    let mut messages = Vec::with_capacity(entries.len());
    let mut entry_indices = Vec::with_capacity(entries.len());
    let mut message_tokens = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let Some((role, text)) = render_history_entry(entry) else {
            continue;
        };
        message_tokens.push(estimate_tokens(&text));
        let message = match role {
            ChatRole::User => Message::user(text),
            ChatRole::Assistant => Message::assistant(text),
        };
        messages.push(Arc::new(message));
        entry_indices.push(index);
    }
    (messages, entry_indices, message_tokens)
}

/// 按共享 Token 估算器复刻 rig-memory `find_cut_point` 的切点语义。
///
/// 设计原理（Why）：rig-memory 默认按约 3.5 字符/Token 估算，会低估中文上下文并
/// 导致切点过多保留尾部历史；这里沿用其“从最新消息向旧累积、达到预算后切分、
/// overflowed 时允许把超预算的最后一条也摘要”的规则，但使用与上下文统计一致的
/// CJK 感知估算器，避免中文会话触发阈值与切点预算失真。
pub(crate) fn find_cut_point_by_estimated_tokens(
    message_tokens: &[u32],
    keep_recent_tokens: u64,
    overflowed: bool,
) -> usize {
    let end = message_tokens.len();
    let mut accumulated = 0u64;
    for at in (0..end).rev() {
        let tokens = u64::from(message_tokens.get(at).copied().unwrap_or(0));
        if tokens == 0 {
            continue;
        }
        accumulated = accumulated.saturating_add(tokens);
        if accumulated >= keep_recent_tokens {
            let mut cut = at;
            if overflowed && cut.saturating_add(1) == end {
                cut = end;
            }
            return cut;
        }
    }
    0
}

/// 拆分最近一次压缩摘要与之后的新记录。
pub fn split_previous_compaction<'a>(
    entries: &[&'a SessionEntry],
) -> (Option<&'a str>, Vec<&'a SessionEntry>) {
    if let Some(position) = entries
        .iter()
        .rposition(|entry| matches!(entry.kind, SessionEntryKind::Compaction { .. }))
    {
        let summary = match &entries[position].kind {
            SessionEntryKind::Compaction { summary, .. } => Some(summary.as_str()),
            _ => None,
        };
        (summary, entries[position + 1..].to_vec())
    } else {
        (None, entries.to_vec())
    }
}

/// 将待压缩记录序列化为摘要模型输入；复用 rig-memory 的规范化会话序列化能力
/// （省略思考内容、工具结果按 2000 字符截断、标注说话方）。
pub fn build_compaction_transcript(entries: &[&SessionEntry]) -> String {
    let (_, after_previous) = split_previous_compaction(entries);
    let (messages, _, _) = model_messages_with_entries(&after_previous);
    if messages.is_empty() {
        return String::new();
    }
    rig_memory::serialize_conversation(&messages)
}

/// 生成摘要网络请求附加的工作状态提示（复用会话工作状态提取）。
pub fn build_compaction_working_state_hint(entries: &[&SessionEntry]) -> String {
    let state = SessionWorkingState::from_entry_refs(entries, "");
    state.render_markdown()
}

#[cfg(test)]
mod tests {
    use super::{
        build_compaction_transcript, entries_since_last_compaction,
        find_cut_point_by_estimated_tokens, should_compact_history, split_previous_compaction,
        truncate_tool_output,
    };
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

    fn user_entry(text: &str) -> SessionEntry {
        SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: text.to_owned(),
                images: vec![],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        )
    }

    #[test]
    fn truncate_strips_ansi_and_keeps_head_tail() {
        let raw = format!("\x1b[31mERROR_START\x1b[0m {}\nTAIL_END", "x".repeat(500));
        let clipped = truncate_tool_output(&raw, 120);
        assert!(!clipped.contains("\x1b[31m"));
        assert!(clipped.contains("ERROR_START"));
        assert!(clipped.contains("TAIL_END"));
        assert!(clipped.contains("已省略中间"));
    }

    #[test]
    fn compaction_slice_starts_from_latest_summary() {
        let e1 = SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "旧问题".to_owned(),
                images: vec![],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let e2 = SessionEntry::new(
            None,
            SessionEntryKind::Compaction {
                summary: "摘要".to_owned(),
                first_kept_entry_id: e1.id.clone(),
                context_breakdown: None,
            },
        );
        let e3 = SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "新问题".to_owned(),
                images: vec![],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let list = vec![&e1, &e2, &e3];
        let kept = entries_since_last_compaction(&list);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn should_compact_history_counts_extra_model_context() {
        let message = user_entry(&"a".repeat(4000));
        let entries = vec![&message];
        assert!(!should_compact_history(&entries, 8192, 0));
        assert!(should_compact_history(&entries, 8192, 6000));
        assert!(!should_compact_history(&entries, 0, 100000));
    }

    #[test]
    fn should_compact_history_uses_cjk_aware_estimator() {
        let chinese = user_entry(&"中".repeat(7000));
        let entries = vec![&chinese];
        assert!(should_compact_history(&entries, 8192, 0));
    }

    #[test]
    fn cut_point_keeps_budget_and_handles_overflowed_tail() {
        assert_eq!(
            find_cut_point_by_estimated_tokens(&[100, 100, 100], 150, false),
            1
        );
        assert_eq!(
            find_cut_point_by_estimated_tokens(&[100, 100, 100], 150, true),
            1
        );
        assert_eq!(find_cut_point_by_estimated_tokens(&[1000], 200, false), 0);
        assert_eq!(find_cut_point_by_estimated_tokens(&[1000], 200, true), 1);
    }

    #[test]
    fn transcript_serializes_new_messages_and_keeps_previous_summary_separate() {
        let old = user_entry("旧问题");
        let summary = SessionEntry::new(
            None,
            SessionEntryKind::Compaction {
                summary: "旧摘要".to_owned(),
                first_kept_entry_id: old.id.clone(),
                context_breakdown: None,
            },
        );
        let latest = user_entry("新问题");
        let entries = vec![&old, &summary, &latest];
        let (previous, _) = split_previous_compaction(&entries);
        assert_eq!(previous, Some("旧摘要"));
        let transcript = build_compaction_transcript(&entries);
        assert!(transcript.contains("[User]: 新问题"));
        assert!(!transcript.contains("旧问题"));
    }
}
