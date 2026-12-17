//! 会话工作状态提取、上下文超限（413）识别与激进降级压缩。
//!
//! 设计原理（Why）：
//! - 即使在发送前按字符估算了 Token，不同模型的分词器仍可能触发 `413` 或 `context_length_exceeded`；
//! - 长会话裁剪旧消息后，模型容易遗忘初始目标与已排查结论；
//! - 本模块从现有分支提取轻量的 [`SessionWorkingState`]，在激进压缩后将其重注入系统提示词，确保降级重试不失忆。

use crate::compaction::{
    find_cut_point_by_estimated_tokens, model_messages_with_entries, split_previous_compaction,
    truncate_tool_output,
};
use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

/// 供压缩重注入的轻量会话工作状态。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionWorkingState {
    pub user_goal: String,
    pub confirmed_facts: Vec<String>,
    pub edited_files: Vec<String>,
    pub blockers: Vec<String>,
    pub recent_output_handles: Vec<String>,
}

impl SessionWorkingState {
    /// 从历史分支与当前提问提炼会话工作状态。
    pub fn from_history(entries: &[SessionEntry], current_prompt: &str) -> Self {
        let refs: Vec<&SessionEntry> = entries.iter().collect();
        Self::from_entry_refs(&refs, current_prompt)
    }

    /// 从借用切片提炼工作状态，避免仅为遍历克隆整段会话历史。
    pub fn from_entry_refs(entries: &[&SessionEntry], current_prompt: &str) -> Self {
        let mut state = Self::default();
        for entry in entries {
            match &entry.kind {
                SessionEntryKind::Message { role, text, .. } if *role == ChatRole::User => {
                    if state.user_goal.is_empty() && !text.trim().is_empty() {
                        state.user_goal = clip_one_line(text, 180);
                    }
                }
                SessionEntryKind::ToolRecord {
                    tool_name,
                    summary,
                    output,
                    ok,
                    ..
                } => {
                    if *ok {
                        if tool_name == "remote_fs"
                            && (summary.starts_with("edit ") || summary.starts_with("mkdir "))
                        {
                            push_unique(&mut state.edited_files, summary.clone(), 12);
                        } else if tool_name == "propose_host_memory" {
                            push_unique(&mut state.confirmed_facts, summary.clone(), 10);
                        }
                    } else {
                        push_unique(
                            &mut state.blockers,
                            format!(
                                "{tool_name}({}): {}",
                                clip_one_line(summary, 60),
                                clip_one_line(output, 80)
                            ),
                            8,
                        );
                    }
                    extract_output_handles(output, &mut state.recent_output_handles);
                }
                _ => {}
            }
        }
        if state.user_goal.is_empty() && !current_prompt.trim().is_empty() {
            state.user_goal = clip_one_line(current_prompt, 180);
        }
        state
    }

    /// 渲染为可注入系统提示词的紧凑 Markdown 块。
    pub fn render_markdown(&self) -> String {
        let mut lines = Vec::new();
        if !self.user_goal.is_empty() {
            lines.push(format!("- 初始目标: {}", self.user_goal));
        }
        if !self.confirmed_facts.is_empty() {
            lines.push(format!("- 已确认结论: {}", self.confirmed_facts.join("；")));
        }
        if !self.edited_files.is_empty() {
            lines.push(format!("- 已修改路径: {}", self.edited_files.join("，")));
        }
        if !self.blockers.is_empty() {
            lines.push(format!("- 最近异常/阻塞: {}", self.blockers.join("；")));
        }
        if !self.recent_output_handles.is_empty() {
            lines.push(format!(
                "- 可读取的完整输出句柄: {}",
                self.recent_output_handles.join("，")
            ));
        }
        lines.join("\n")
    }
}

/// 判断模型调用错误原因是否属于请求体过大或上下文超限（413 / Context Overflow）。
pub fn is_context_overflow_error(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    const MARKERS: [&str; 9] = [
        "413",
        "context_length_exceeded",
        "maximum context length",
        "prompt is too long",
        "too many tokens",
        "request entity too large",
        "payload too large",
        "input is too long",
        "token limit",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// 自动压缩参数对象：复用 rig-memory 的 Token 预算切点与安全切分规则。
pub struct CompactHistoryParams<'a> {
    pub state: &'a SessionWorkingState,
    /// 最近保留消息约占用的 Token 预算（由 `CompactionSettings` 推导）。
    pub keep_recent_tokens: u64,
    /// 保留记录中工具输出与附件允许的最大字符数。
    pub max_tool_chars: usize,
    /// 是否由上下文超限（413）触发，允许把单条超大消息也纳入摘要。
    pub overflowed: bool,
}

/// 对历史分支执行模型可见上下文压缩：使用 rig-memory 的 Token 预算切点选择保留尾部，
/// 将旧历史并入带工作状态与既有摘要的合成 Compaction 节点，并收紧保留记录中的工具输出。
///
/// 返回 `None` 表示当前预算下没有需要摘要的旧消息（全部历史都在保留预算内）。
pub fn aggressive_compact_history(
    entries: &[SessionEntry],
    params: CompactHistoryParams<'_>,
) -> Option<Vec<SessionEntry>> {
    let refs: Vec<&SessionEntry> = entries.iter().collect();
    let (previous_summary, after_previous) = split_previous_compaction(&refs);
    let (messages, entry_indices, message_tokens) = model_messages_with_entries(&after_previous);
    if messages.is_empty() {
        return None;
    }
    let first_kept_message = find_cut_point_by_estimated_tokens(
        &message_tokens,
        params.keep_recent_tokens,
        params.overflowed,
    );
    if first_kept_message == 0 {
        return None;
    }
    let tail_start = entry_indices
        .get(first_kept_message)
        .copied()
        .unwrap_or(after_previous.len());
    let rendered_state = params.state.render_markdown();
    let state_text = if rendered_state.trim().is_empty() {
        "早期历史已压缩，请基于最近上下文继续完成任务。".to_owned()
    } else {
        rendered_state
    };
    let summary_text = match previous_summary
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(previous) => format!("此前压缩摘要：\n{previous}\n\n最新工作状态：\n{state_text}"),
        None => format!("早期历史已压缩，关键工作状态如下:\n{state_text}"),
    };
    let first_kept = after_previous
        .get(tail_start)
        .map(|entry| entry.id.clone())
        .unwrap_or_default();
    let mut compacted = Vec::with_capacity(after_previous.len().saturating_sub(tail_start) + 1);
    compacted.push(SessionEntry::new(
        None,
        SessionEntryKind::Compaction {
            summary: summary_text,
            first_kept_entry_id: first_kept,
            context_breakdown: None,
        },
    ));
    for entry in &after_previous[tail_start..] {
        let mut cloned = (*entry).clone();
        if let SessionEntryKind::ToolRecord { output, .. } = &mut cloned.kind {
            *output = truncate_tool_output(output, params.max_tool_chars.max(128));
        } else if let SessionEntryKind::Attachment { content, .. } = &mut cloned.kind {
            *content = truncate_tool_output(content, params.max_tool_chars.max(128));
        }
        compacted.push(cloned);
    }
    Some(compacted)
}

fn push_unique(list: &mut Vec<String>, value: String, cap: usize) {
    let trimmed = value.trim();
    if trimmed.is_empty() || list.iter().any(|existing| existing == trimmed) {
        return;
    }
    list.push(trimmed.to_owned());
    if list.len() > cap {
        list.remove(0);
    }
}

fn clip_one_line(raw: &str, max_chars: usize) -> String {
    let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single.chars().count();
    if count <= max_chars {
        single
    } else {
        let head: String = single.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

fn extract_output_handles(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some(pos) = rest.find("output_id=") {
        let after = &rest[pos + "output_id=".len()..];
        let id: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        if !id.is_empty() {
            push_unique(out, id, 8);
        }
        rest = after;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CompactHistoryParams, SessionWorkingState, aggressive_compact_history,
        is_context_overflow_error,
    };
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};

    #[test]
    fn detects_context_overflow_variants() {
        assert!(is_context_overflow_error(
            "HTTP 413 Request Entity Too Large"
        ));
        assert!(is_context_overflow_error(
            "error code: context_length_exceeded"
        ));
        assert!(is_context_overflow_error(
            "This model's maximum context length is 128000"
        ));
        assert!(!is_context_overflow_error("connection reset by peer"));
    }

    #[test]
    fn extracts_working_state_and_compacts_history() {
        let e1 = SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "排查 nginx 502 错误".to_owned(),
                images: vec![],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let e2 = SessionEntry::new(
            Some(e1.id.clone()),
            SessionEntryKind::ToolRecord {
                tool_name: "remote_fs".to_owned(),
                summary: "edit /etc/nginx/nginx.conf".to_owned(),
                output: format!("{} output_id=out-1234abcd", "x".repeat(2000)),
                ok: true,
                duration_ms: 0,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );
        let e3 = SessionEntry::new(
            Some(e2.id.clone()),
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: "nginx -t".to_owned(),
                output: "syntax ok".to_owned(),
                ok: false,
                duration_ms: 0,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );

        let entries = vec![e1, e2, e3];
        let state = SessionWorkingState::from_history(&entries, "");
        assert_eq!(state.user_goal, "排查 nginx 502 错误");
        assert_eq!(state.edited_files, vec!["edit /etc/nginx/nginx.conf"]);
        assert_eq!(state.recent_output_handles, vec!["out-1234abcd"]);
        assert_eq!(state.blockers.len(), 1);

        let compacted = aggressive_compact_history(
            &entries,
            CompactHistoryParams {
                state: &state,
                keep_recent_tokens: 1,
                max_tool_chars: 200,
                overflowed: false,
            },
        )
        .expect("历史超过保留预算时应生成压缩结果");
        assert_eq!(compacted.len(), 2);
        assert!(matches!(
            compacted[0].kind,
            SessionEntryKind::Compaction { .. }
        ));
        assert!(matches!(
            compacted[1].kind,
            SessionEntryKind::ToolRecord { .. }
        ));
    }

    #[test]
    fn compaction_merges_previous_summary_and_truncates_kept_tool_output() {
        let old = SessionEntry::new(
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
        let summary = SessionEntry::new(
            None,
            SessionEntryKind::Compaction {
                summary: "旧摘要".to_owned(),
                first_kept_entry_id: old.id.clone(),
                context_breakdown: None,
            },
        );
        let long_output = "x".repeat(1000);
        let tool = SessionEntry::new(
            None,
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: "cat file".to_owned(),
                output: long_output.clone(),
                ok: true,
                duration_ms: 0,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );
        let latest = SessionEntry::new(
            None,
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: "tail log".to_owned(),
                output: long_output,
                ok: true,
                duration_ms: 0,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );
        let entries = vec![summary, tool, latest];
        let state = SessionWorkingState::from_history(&entries, "");
        let compacted = aggressive_compact_history(
            &entries,
            CompactHistoryParams {
                state: &state,
                keep_recent_tokens: 1,
                max_tool_chars: 50,
                overflowed: false,
            },
        )
        .expect("历史超过保留预算时应生成压缩结果");
        assert_eq!(compacted.len(), 2);
        match &compacted[0].kind {
            SessionEntryKind::Compaction { summary, .. } => {
                assert!(summary.contains("此前压缩摘要"));
                assert!(summary.contains("旧摘要"));
            }
            other => panic!("首条应为压缩节点，实际为 {other:?}"),
        }
        match &compacted[1].kind {
            SessionEntryKind::ToolRecord { output, .. } => {
                assert!(output.contains("已省略中间"));
                assert!(output.len() < 1000);
            }
            other => panic!("尾部应为工具记录，实际为 {other:?}"),
        }
    }
}
