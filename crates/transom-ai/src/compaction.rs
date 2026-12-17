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
use transom_ai_contracts::COMPACTION_SUMMARY_PREFIX;
use transom_ai_contracts::policy::HostProtection;
use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

mod preamble;
pub use preamble::{PreambleExtra, build_system_preamble, build_system_preamble_with_extra};

/// 发给模型的单次工具输出最大字符数（保留头尾）。
pub const DEFAULT_TOOL_OUTPUT_LIMIT: usize = 8_000;

/// 触发上下文压缩的窗口占用比例阈值（75%）。
pub const COMPACTION_RATIO_THRESHOLD: f32 = 0.75;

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

/// 判断当前分支上下文是否达到需要压缩摘要的阈值。
pub fn needs_compaction(entries: &[&SessionEntry], context_window: u32) -> bool {
    if context_window == 0 {
        return false;
    }
    let slice = entries_since_last_compaction(entries);
    let total_tokens: u32 = slice
        .iter()
        .map(|entry| match &entry.kind {
            SessionEntryKind::Message { text, .. } => estimate_tokens(text),
            SessionEntryKind::Reasoning { text } => estimate_tokens(text),
            SessionEntryKind::ToolRecord {
                summary, output, ..
            } => estimate_tokens(summary).saturating_add(estimate_tokens(output)),
            SessionEntryKind::Compaction { summary, .. } => estimate_tokens(summary),
            SessionEntryKind::Attachment { content, .. } => estimate_tokens(content),
            SessionEntryKind::Header { .. } | SessionEntryKind::AuditNotice { .. } => 16,
        })
        .fold(0u32, u32::saturating_add);

    let threshold = ((context_window as f32) * COMPACTION_RATIO_THRESHOLD) as u32;
    total_tokens >= threshold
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

/// 将裁剪后的树状分支转换为紧凑的对话文本摘要对（供 `rig` 历史消息转换使用）。
pub fn extract_turn_pairs(entries: &[&SessionEntry]) -> Vec<(ChatRole, String)> {
    let effective = entries_since_last_compaction(entries);
    let mut turns = Vec::with_capacity(effective.len());
    for entry in effective {
        match &entry.kind {
            SessionEntryKind::Compaction { summary, .. } => {
                turns.push((
                    ChatRole::Assistant,
                    format!("{COMPACTION_SUMMARY_PREFIX}{summary}"),
                ));
            }
            SessionEntryKind::Message { role, text, .. } => {
                if !text.trim().is_empty() {
                    turns.push((*role, text.clone()));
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
                turns.push((
                    ChatRole::Assistant,
                    format!("[工具记录 {tool_name} ({status})]\n请求: {summary}\n输出:\n{clipped}"),
                ));
            }
            SessionEntryKind::Attachment { label, content } => {
                turns.push((ChatRole::User, format!("[附加上下文: {label}]\n{content}")));
            }
            SessionEntryKind::Header { .. }
            | SessionEntryKind::Reasoning { .. }
            | SessionEntryKind::AuditNotice { .. } => {}
        }
    }
    turns
}

#[cfg(test)]
mod tests {
    use super::{entries_since_last_compaction, truncate_tool_output};
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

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
}
