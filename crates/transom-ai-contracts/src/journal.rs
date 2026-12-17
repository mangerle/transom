//! AI 运行期有序事件日志与检查点契约。
//!
//! 设计原理（Why）：
//! - 运行中途异常退出时，只有轮次结束才会写入正式会话条目；为避免半截输出丢失，
//!   运行期以带单调序号的事件日志与文本检查点保存可恢复现场；
//! - 事件数量与文本体积都设置上限，防止异常长输出膨胀数据库；超过上限时保留最新
//!   事件与尾部文本，恢复后仍能给出有意义的失败结算；
//! - 检查点只描述运行输入输出快照，不依赖控制平面或界面类型，供运行时、存储与
//!   恢复流程共享。

use serde::{Deserialize, Serialize};

/// 单个运行日志允许保留的最大事件数。
pub const MAX_JOURNAL_EVENTS: usize = 256;
/// 检查点中单段文本（思考或正文）允许保留的最大字节数。
pub const MAX_JOURNAL_TEXT_BYTES: usize = 256 * 1024;

/// 有序运行日志事件类型。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunJournalEventKind {
    /// 运行已创建检查点。
    Started,
    /// 工具开始执行（立即落盘）。
    ToolStarted {
        call_id: String,
        tool_name: String,
        summary: String,
    },
    /// 工具执行完成（立即落盘）。
    ToolFinished { call_id: String, ok: bool },
    /// 权限或审批请求已发出（立即落盘）。
    PermissionRequested { summary: String },
    /// 模型输出轮次已完成并写入正式会话条目。
    TurnBoundary,
    /// 进入最终结算阶段。
    SettlementStarted,
}

/// 带全局单调序号的日志事件。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJournalEvent {
    pub seq: u64,
    #[serde(flatten)]
    pub kind: RunJournalEventKind,
}

/// 单次运行的可恢复检查点快照。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunJournalCheckpoint {
    pub run_id: String,
    pub conversation_id: String,
    #[serde(default)]
    pub model_id: String,
    /// 部分文本应挂载到的会话树父节点（已落盘的最后一条条目）。
    #[serde(default)]
    pub parent_entry_id: Option<String>,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub reasoning: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub events: Vec<RunJournalEvent>,
}

impl RunJournalCheckpoint {
    /// 创建空检查点。
    pub fn new(
        run_id: impl Into<String>,
        conversation_id: impl Into<String>,
        model_id: impl Into<String>,
        parent_entry_id: Option<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            conversation_id: conversation_id.into(),
            model_id: model_id.into(),
            parent_entry_id,
            seq: 0,
            reasoning: String::new(),
            text: String::new(),
            events: Vec::new(),
        }
    }

    /// 追加一条有序事件并返回其序号；超过上限时淘汰最旧事件但序号继续递增。
    pub fn push_event(&mut self, kind: RunJournalEventKind) -> u64 {
        self.seq = self.seq.saturating_add(1);
        self.events.push(RunJournalEvent {
            seq: self.seq,
            kind,
        });
        if self.events.len() > MAX_JOURNAL_EVENTS {
            let overflow = self.events.len() - MAX_JOURNAL_EVENTS;
            self.events.drain(..overflow);
        }
        self.seq
    }

    /// 追加思考增量并限制保留字节数（保留尾部）。
    pub fn append_reasoning(&mut self, delta: &str) {
        append_bounded_tail(&mut self.reasoning, delta, MAX_JOURNAL_TEXT_BYTES);
    }

    /// 追加正文增量并限制保留字节数（保留尾部）。
    pub fn append_text(&mut self, delta: &str) {
        append_bounded_tail(&mut self.text, delta, MAX_JOURNAL_TEXT_BYTES);
    }

    /// 轮次已写入正式会话记录后推进父节点并清空未落盘文本。
    pub fn reset_after_turn(&mut self, parent_entry_id: Option<String>) {
        self.parent_entry_id = parent_entry_id;
        self.reasoning.clear();
        self.text.clear();
        self.push_event(RunJournalEventKind::TurnBoundary);
    }

    /// 变更后续事件挂载的父节点（例如工具记录落盘后）。
    pub fn set_parent_entry(&mut self, parent_entry_id: Option<String>) {
        self.parent_entry_id = parent_entry_id;
    }
}

fn append_bounded_tail(target: &mut String, delta: &str, max_bytes: usize) {
    if delta.is_empty() {
        return;
    }
    if target.len().saturating_add(delta.len()) <= max_bytes {
        target.push_str(delta);
        return;
    }
    let combined = format!("{target}{delta}");
    let mut start = combined.len().saturating_sub(max_bytes);
    while start < combined.len() && !combined.is_char_boundary(start) {
        start += 1;
    }
    *target = combined[start..].to_owned();
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_JOURNAL_EVENTS, MAX_JOURNAL_TEXT_BYTES, RunJournalCheckpoint, RunJournalEventKind,
    };

    #[test]
    fn journal_events_keep_monotonic_seq_and_bound_history() {
        let mut checkpoint = RunJournalCheckpoint::new("run-1", "conv-1", "model", None);
        for idx in 0..(MAX_JOURNAL_EVENTS + 5) {
            checkpoint.push_event(RunJournalEventKind::ToolStarted {
                call_id: format!("c{idx}"),
                tool_name: "remote_exec".to_owned(),
                summary: "id".to_owned(),
            });
        }
        assert_eq!(checkpoint.seq, (MAX_JOURNAL_EVENTS + 5) as u64);
        assert_eq!(checkpoint.events.len(), MAX_JOURNAL_EVENTS);
        assert_eq!(checkpoint.events.first().map(|e| e.seq), Some(6));
        assert_eq!(
            checkpoint.events.last().map(|e| e.seq),
            Some(checkpoint.seq)
        );
    }

    #[test]
    fn text_checkpoint_keeps_utf8_tail_and_resets_after_turn() {
        let mut checkpoint = RunJournalCheckpoint::new("run-1", "conv-1", "model", None);
        checkpoint.append_text(&"输".repeat(MAX_JOURNAL_TEXT_BYTES));
        checkpoint.append_text("结尾");
        assert!(checkpoint.text.is_char_boundary(0));
        assert!(checkpoint.text.ends_with("结尾"));
        assert!(checkpoint.text.len() <= MAX_JOURNAL_TEXT_BYTES);
        checkpoint.reset_after_turn(Some("entry-1".to_owned()));
        assert!(checkpoint.text.is_empty());
        assert_eq!(checkpoint.parent_entry_id.as_deref(), Some("entry-1"));
        assert_eq!(checkpoint.seq, 1);
    }
}
