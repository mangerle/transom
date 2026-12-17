//! 模型可见上下文账本：将持久化会话条目单向投影为结构化模型消息与 Token 账目。
//!
//! 设计原理（Why）：
//! - 会话树承担审计、分支与 UI 展示，模型上下文是它的一个派生视图；运行时历史、压缩切点、
//!   上下文统计与摘要输入必须共用同一投影规则，避免“界面看到的历史”和“模型看到的历史”分叉；
//! - 工具记录投影为结构的 assistant tool call + user tool result（而非助手自述文本），
//!   历史图片按 data URL 还原为多模态内容，使跨轮恢复保留原始语义；
//! - 估算器与上下文扩展共享 CJK 感知规则，图片按统一保守常量计入，保证触发阈值、切点与统计口径一致。

use std::sync::Arc;

use rig_core::message::{
    AssistantContent, AssistantMessage, CallId, Message, ToolCall, ToolFunction, ToolName,
    ToolResultContent, UserContent,
};

use crate::compaction::{HISTORY_TOOL_OUTPUT_CHAR_LIMIT, truncate_tool_output};
use transom_ai_contracts::COMPACTION_SUMMARY_PREFIX;
use transom_ai_contracts::estimate_tokens;
use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

/// 单张图片进入模型上下文时的保守 Token 估算。
pub const IMAGE_TOKEN_ESTIMATE: u32 = 1024;

/// 单条会话条目投影后的模型消息与分项 Token。
#[derive(Clone)]
pub(crate) struct ProjectedEntry {
    pub entry_index: usize,
    pub messages: Vec<Arc<Message>>,
    pub total_tokens: u32,
    pub history_tokens: u32,
    pub tool_output_tokens: u32,
    pub image_tokens: u32,
}

impl ProjectedEntry {
    fn text_only(entry_index: usize, message: Message, text: &str) -> Self {
        let tokens = estimate_tokens(text);
        Self {
            entry_index,
            messages: vec![Arc::new(message)],
            total_tokens: tokens,
            history_tokens: tokens,
            tool_output_tokens: 0,
            image_tokens: 0,
        }
    }
}

/// 将单条会话记录投影为结构化模型消息；不可见记录（思考/头部/审计）返回 `None`。
pub(crate) fn project_entry(entry: &SessionEntry, entry_index: usize) -> Option<ProjectedEntry> {
    match &entry.kind {
        SessionEntryKind::Compaction { summary, .. } => {
            let rendered = format!("{COMPACTION_SUMMARY_PREFIX}{summary}");
            Some(ProjectedEntry::text_only(
                entry_index,
                Message::assistant(rendered.clone()),
                &rendered,
            ))
        }
        SessionEntryKind::Message {
            role, text, images, ..
        } => {
            if text.trim().is_empty() && images.is_empty() {
                return None;
            }
            match role {
                ChatRole::Assistant => {
                    if text.trim().is_empty() {
                        return None;
                    }
                    Some(ProjectedEntry::text_only(
                        entry_index,
                        Message::assistant(text.clone()),
                        text,
                    ))
                }
                ChatRole::User => Some(project_user_message(entry_index, text, images)),
            }
        }
        SessionEntryKind::ToolRecord {
            tool_name,
            summary,
            output,
            ok,
            ..
        } => Some(project_tool_record(
            entry_index,
            entry,
            tool_name,
            summary,
            output,
            *ok,
        )),
        SessionEntryKind::Attachment { label, content } => {
            let rendered = format!("[附加上下文: {label}]\n{content}");
            Some(ProjectedEntry {
                entry_index,
                messages: vec![Arc::new(Message::user(rendered.clone()))],
                total_tokens: estimate_tokens(&rendered),
                history_tokens: estimate_tokens(&rendered),
                tool_output_tokens: 0,
                image_tokens: 0,
            })
        }
        SessionEntryKind::Reasoning { .. }
        | SessionEntryKind::Header { .. }
        | SessionEntryKind::AuditNotice { .. } => None,
    }
}

fn project_user_message(entry_index: usize, text: &str, images: &[String]) -> ProjectedEntry {
    let text_tokens = estimate_tokens(text);
    let mut contents = Vec::with_capacity(images.len() + usize::from(!text.is_empty()));
    if !text.is_empty() {
        contents.push(UserContent::text(text.to_owned()));
    }
    let mut image_count = 0u32;
    for raw in images {
        let Some((media_type, b64)) = parse_image_data_url(raw) else {
            continue;
        };
        contents.push(UserContent::image_base64(b64, Some(media_type), None));
        image_count = image_count.saturating_add(1);
    }
    let image_tokens = image_count.saturating_mul(IMAGE_TOKEN_ESTIMATE);
    ProjectedEntry {
        entry_index,
        messages: vec![Arc::new(Message::User { content: contents })],
        total_tokens: text_tokens.saturating_add(image_tokens),
        history_tokens: text_tokens,
        tool_output_tokens: 0,
        image_tokens,
    }
}

fn project_tool_record(
    entry_index: usize,
    entry: &SessionEntry,
    tool_name: &str,
    summary: &str,
    output: &str,
    ok: bool,
) -> ProjectedEntry {
    let status = if ok { "成功" } else { "失败" };
    let prefix = format!("[工具记录 {tool_name} ({status})]\n请求: {summary}\n输出:\n");
    let clipped = truncate_tool_output(output, HISTORY_TOOL_OUTPUT_CHAR_LIMIT);
    let history_tokens = estimate_tokens(&prefix);
    let output_tokens = estimate_tokens(&clipped);
    let total_tokens = history_tokens.saturating_add(output_tokens);

    let Ok(name) = ToolName::new(tool_name) else {
        let rendered = format!("{prefix}{clipped}");
        return ProjectedEntry::text_only(
            entry_index,
            Message::assistant(rendered.clone()),
            &rendered,
        );
    };
    let call_id = CallId::from_wire(format!("call-{}", entry.id));
    let arguments = serde_json::json!({ "summary": summary });
    let call = ToolCall::new(call_id, ToolFunction::new(name.clone(), arguments));
    let call_message = Message::Assistant(AssistantMessage::new(vec![AssistantContent::ToolCall(
        call.clone(),
    )]));
    let mut result = call.result(vec![ToolResultContent::text(clipped)]);
    result.is_error = !ok;
    let result_message = Message::tool_results(vec![result]);
    ProjectedEntry {
        entry_index,
        messages: vec![Arc::new(call_message), Arc::new(result_message)],
        total_tokens,
        history_tokens,
        tool_output_tokens: output_tokens,
        image_tokens: 0,
    }
}

/// 将有序会话条目投影为 `ProjectedEntry` 列表（保持输入顺序，自动跳过不可见节点）。
pub(crate) fn project_entries<'a>(
    entries: impl IntoIterator<Item = &'a SessionEntry>,
) -> Vec<ProjectedEntry> {
    entries
        .into_iter()
        .enumerate()
        .filter_map(|(entry_index, entry)| project_entry(entry, entry_index))
        .collect()
}

/// 将投影结果展开为 rig `Message` 历史。
pub(crate) fn flatten_messages(projected: &[ProjectedEntry]) -> Vec<Message> {
    let capacity = projected.iter().map(|entry| entry.messages.len()).sum();
    let mut messages = Vec::with_capacity(capacity);
    for entry in projected {
        for message in &entry.messages {
            messages.push((**message).clone());
        }
    }
    messages
}

/// 合并相邻同角色消息，满足要求角色交替的供应商协议，同时保留工具调用/结果的块顺序。
pub(crate) fn merge_adjacent_messages(messages: Vec<Message>) -> Vec<Message> {
    let mut merged: Vec<Message> = Vec::with_capacity(messages.len());
    for message in messages {
        match message {
            Message::User { content } => {
                if let Some(Message::User { content: last }) = merged.last_mut() {
                    last.extend(content);
                } else {
                    merged.push(Message::User { content });
                }
            }
            Message::Assistant(reply) => {
                if let Some(Message::Assistant(last)) = merged.last_mut() {
                    last.content.extend(reply.content);
                } else {
                    merged.push(Message::Assistant(reply));
                }
            }
            other => merged.push(other),
        }
    }
    merged
}

/// 汇总投影条目的模型可见 Token 数。
pub(crate) fn total_tokens(projected: &[ProjectedEntry]) -> u32 {
    projected
        .iter()
        .map(|entry| entry.total_tokens)
        .fold(0u32, u32::saturating_add)
}

/// 按条目边界执行 Token 预算切点（语义与 rig-memory `find_cut_point` 一致，但统一按条目计账）。
///
/// 返回从该条目开始保留的索引；返回 `0` 表示全部历史都在预算内，无需摘要。
pub(crate) fn find_cut_point(
    projected: &[ProjectedEntry],
    keep_recent_tokens: u64,
    overflowed: bool,
) -> usize {
    let end = projected.len();
    let mut accumulated = 0u64;
    for at in (0..end).rev() {
        let tokens = projected
            .get(at)
            .map_or(0, |entry| u64::from(entry.total_tokens));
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

/// 将 `data:<mime>;base64,...`（或裸 base64）解析为媒体类型与载荷。
pub(crate) fn parse_image_data_url(
    raw: &str,
) -> Option<(rig_core::message::ImageMediaType, String)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (mime, data) = if let Some(rest) = raw.strip_prefix("data:") {
        let (meta, data) = rest.split_once(";base64,")?;
        let mime = meta.split(';').next().unwrap_or("image/png").trim();
        (mime, data)
    } else {
        ("image/png", raw)
    };
    if data.is_empty() {
        return None;
    }
    let media = match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => rig_core::message::ImageMediaType::JPEG,
        "image/webp" => rig_core::message::ImageMediaType::WEBP,
        "image/gif" => rig_core::message::ImageMediaType::GIF,
        "image/png" => rig_core::message::ImageMediaType::PNG,
        _ => return None,
    };
    Some((media, data.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{IMAGE_TOKEN_ESTIMATE, flatten_messages, project_entries, total_tokens};
    use rig_core::message::{AssistantContent, Message, UserContent};
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

    #[test]
    fn tool_record_projects_to_structured_tool_call_and_result() {
        let tool = SessionEntry::new(
            None,
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: "uptime".to_owned(),
                output: "load average: 0.1".to_owned(),
                ok: true,
                duration_ms: 5,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );
        let projected = project_entries([&tool]);
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].messages.len(), 2);
        let messages = flatten_messages(&projected);
        match &messages[0] {
            Message::Assistant(reply) => {
                let AssistantContent::ToolCall(call) = &reply.content[0] else {
                    panic!("首条应为结构化工具调用");
                };
                assert_eq!(call.function.name.as_str(), "remote_exec");
                match &messages[1] {
                    Message::User { content } => match &content[0] {
                        UserContent::ToolResult(result) => {
                            assert_eq!(result.call, call.id);
                            assert!(!result.is_error);
                            assert!(
                                result.content[0]
                                    .as_text()
                                    .is_some_and(|text| text.contains("load average"))
                            );
                        }
                        other => panic!("工具结果类型错误: {other:?}"),
                    },
                    other => panic!("第二条应为工具结果用户消息: {other:?}"),
                }
            }
            other => panic!("首条消息类型错误: {other:?}"),
        }
    }

    #[test]
    fn user_history_replays_images_and_counts_them_in_ledger() {
        let message = SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "看看截图".to_owned(),
                images: vec!["data:image/png;base64,AAAA".to_owned()],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let projected = project_entries([&message]);
        assert_eq!(projected[0].image_tokens, IMAGE_TOKEN_ESTIMATE);
        assert!(total_tokens(&projected) >= IMAGE_TOKEN_ESTIMATE);
        let messages = flatten_messages(&projected);
        match &messages[0] {
            Message::User { content } => {
                assert!(
                    content
                        .iter()
                        .any(|item| matches!(item, UserContent::Image(_)))
                );
            }
            other => panic!("历史用户消息应携带图片: {other:?}"),
        }
    }
}
