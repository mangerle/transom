//! 上下文编排器、工具输出智能截断与 Compaction 摘要治理。
//!
//! 设计原理（Why）：
//! - 远端日志或命令输出动辄数千行，若直接塞入模型上下文会迅速耗尽窗口并触发 400；
//! - 在工具返回模型前统一做 ANSI 清洗与头尾保留截断（保留开头定位与尾部报错）；
//! - 会话过长时从最近的 [`SessionEntryKind::Compaction`] 节点之后组装历史，保持 Token 可控。

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::redact::redact_secrets_for_model;
use crate::working_state::SessionWorkingState;
use rig_memory::CompactionSettings;
use transom_ai_contracts::policy::HostProtection;
use transom_ai_contracts::session::{SessionEntry, SessionEntryKind};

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
    let projected = crate::context_ledger::project_entries(effective);
    let history_tokens = u64::from(crate::context_ledger::total_tokens(&projected));
    let total = history_tokens.saturating_add(u64::from(extra_tokens));
    compaction_settings_for_window(context_window).should_compact(total, u64::from(context_window))
}

/// 返回模型可见的有效上下文条目序列。
///
/// 遇到最近一次压缩检查点时，路由顺序为：压缩摘要 → 检查点之前保留的尾部条目
/// （`first_kept_entry_id` 指向的首条未摘要记录）→ 检查点之后新增的记录。
/// 这样压缩无需复制尾部消息或制造额外会话分支，完整历史仍保留在会话树中供界面查看。
pub fn entries_since_last_compaction<'a>(entries: &[&'a SessionEntry]) -> Vec<&'a SessionEntry> {
    let Some(pos) = entries
        .iter()
        .rposition(|entry| matches!(entry.kind, SessionEntryKind::Compaction { .. }))
    else {
        return entries.to_vec();
    };
    let mut out = Vec::with_capacity(entries.len().saturating_sub(pos));
    out.push(entries[pos]);
    if let Some(kept_id) = kept_entry_id(entries[pos])
        && !kept_id.trim().is_empty()
        && let Some(kept_pos) = entries[..pos].iter().position(|entry| entry.id == kept_id)
    {
        out.extend(entries[kept_pos..pos].iter().copied());
    }
    out.extend(entries[pos + 1..].iter().copied());
    out
}

fn kept_entry_id(entry: &SessionEntry) -> Option<&str> {
    match &entry.kind {
        SessionEntryKind::Compaction {
            first_kept_entry_id,
            ..
        } => Some(first_kept_entry_id.as_str()),
        _ => None,
    }
}

/// 拆分最近一次压缩摘要与摘要之后尚未被压缩的安全边界记录。
pub fn split_previous_compaction<'a>(
    entries: &[&'a SessionEntry],
) -> (Option<&'a str>, Vec<&'a SessionEntry>) {
    let Some(position) = entries
        .iter()
        .rposition(|entry| matches!(entry.kind, SessionEntryKind::Compaction { .. }))
    else {
        return (None, entries.to_vec());
    };
    let summary = kept_entry_id(entries[position]).and_then(|_| match &entries[position].kind {
        SessionEntryKind::Compaction { summary, .. } => Some(summary.as_str()),
        _ => None,
    });
    let mut after = Vec::with_capacity(entries.len().saturating_sub(position));
    if let Some(kept_id) = kept_entry_id(entries[position])
        && !kept_id.trim().is_empty()
        && let Some(kept_pos) = entries[..position]
            .iter()
            .position(|entry| entry.id == kept_id)
    {
        after.extend(entries[kept_pos..position].iter().copied());
    }
    after.extend(entries[position + 1..].iter().copied());
    (summary, after)
}

/// 将待压缩记录序列化为摘要模型输入；复用 rig-memory 的规范化会话序列化能力
/// （省略思考内容、工具结果按 2000 字符截断、标注说话方）。
pub fn build_compaction_transcript(entries: &[&SessionEntry]) -> String {
    let (_, after_previous) = split_previous_compaction(entries);
    let projected = crate::context_ledger::project_entries(after_previous);
    let messages = crate::context_ledger::flatten_messages(&projected);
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
        build_compaction_transcript, entries_since_last_compaction, should_compact_history,
        split_previous_compaction, truncate_tool_output,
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
                first_kept_entry_id: String::new(),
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
        use crate::context_ledger::{find_cut_point, project_entries};
        let entries: Vec<SessionEntry> = (0..3)
            .map(|idx| user_entry(&format!("消息 {idx} {}", "中".repeat(99))))
            .collect();
        let projected = project_entries(entries.iter());
        assert!(projected.iter().all(|entry| entry.total_tokens > 90));
        let total: u32 = projected.iter().map(|entry| entry.total_tokens).sum();
        assert!(total > 250);
        let cut = find_cut_point(&projected, 150, false);
        assert_eq!(cut, 1);
        assert_eq!(find_cut_point(&projected, 150, true), 1);
        let single = project_entries(std::iter::once(&entries[0]));
        assert_eq!(find_cut_point(&single, 200, false), 0);
        let oversized = user_entry(&"中".repeat(400));
        let projected_oversized = project_entries(std::iter::once(&oversized));
        assert_eq!(find_cut_point(&projected_oversized, 200, false), 0);
        assert_eq!(find_cut_point(&projected_oversized, 200, true), 1);
    }

    #[test]
    fn transcript_serializes_new_messages_and_keeps_previous_summary_separate() {
        let old = user_entry("旧问题");
        let summary = SessionEntry::new(
            None,
            SessionEntryKind::Compaction {
                summary: "旧摘要".to_owned(),
                first_kept_entry_id: String::new(),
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
    #[test]
    fn compaction_boundary_replays_kept_tail_after_summary_without_copying_entries() {
        let e1 = user_entry("旧问题一");
        let e2 = user_entry("旧问题二");
        let e3 = user_entry("最近问题");
        let compaction = SessionEntry::new(
            Some(e3.id.clone()),
            SessionEntryKind::Compaction {
                summary: "早期摘要".to_owned(),
                first_kept_entry_id: e2.id.clone(),
                context_breakdown: None,
            },
        );
        let entries = vec![&e1, &e2, &e3, &compaction];
        let effective = entries_since_last_compaction(&entries);
        assert_eq!(effective.len(), 3);
        assert_eq!(effective[0].id, compaction.id);
        assert_eq!(effective[1].id, e2.id);
        assert_eq!(effective[2].id, e3.id);
        let (previous, remaining) = split_previous_compaction(&entries);
        assert_eq!(previous, Some("早期摘要"));
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].id, e2.id);
    }
}
