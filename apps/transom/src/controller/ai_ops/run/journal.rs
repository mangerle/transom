//! 运行期检查点跟踪器：文本增量节流落盘，关键事件立即落盘。
//!
//! 设计原理（Why）：
//! - 文本增量按 250ms 合并写入，避免逐 token 写 SQLite 放大 I/O；
//! - 工具开始/完成、权限请求与轮次边界必须立即落盘，确保崩溃后恢复现场与真实
//!   进度尽量一致；
//! - 检查点写入失败与其它持久化失败同级处理：记录错误并取消运行，防止后来条目
//!   在失去检查点保护的情况下继续推进。

use std::time::{Duration, Instant};

use transom_ai::AiError;
use transom_ai::{RunJournalCheckpoint, RunJournalEventKind};

use super::super::run_recorder::RunRecorder;

/// 文本增量合并写入检查点的最大间隔。
pub(super) const TEXT_CHECKPOINT_INTERVAL: Duration = Duration::from_millis(250);

pub(super) struct RunJournalTracker {
    recorder: RunRecorder,
    checkpoint: RunJournalCheckpoint,
    dirty: bool,
    last_checkpoint_at: Instant,
}

impl RunJournalTracker {
    /// 创建指定运行的检查点跟踪器。
    pub(super) fn new(
        recorder: RunRecorder,
        run_id: String,
        conversation_id: String,
        model_id: String,
        parent_entry_id: Option<String>,
    ) -> Self {
        Self {
            recorder,
            checkpoint: RunJournalCheckpoint::new(
                run_id,
                conversation_id,
                model_id,
                parent_entry_id,
            ),
            dirty: true,
            last_checkpoint_at: Instant::now(),
        }
    }

    /// 记录运行启动事件并立即写入初始检查点。
    pub(super) async fn start(&mut self) -> Result<(), AiError> {
        self.record_event(RunJournalEventKind::Started);
        self.flush().await
    }

    /// 记录正文增量。
    pub(super) fn record_text(&mut self, delta: &str) {
        self.checkpoint.append_text(delta);
        self.dirty = true;
    }

    /// 记录思考增量。
    pub(super) fn record_reasoning(&mut self, delta: &str) {
        self.checkpoint.append_reasoning(delta);
        self.dirty = true;
    }

    /// 追加有序日志事件，调用方决定立即或延迟落盘。
    pub(super) fn record_event(&mut self, kind: RunJournalEventKind) {
        self.checkpoint.push_event(kind);
        self.dirty = true;
    }

    /// 更新后续半截文本挂载的会话树父节点。
    pub(super) fn set_parent(&mut self, parent_entry_id: Option<String>) {
        self.checkpoint.set_parent_entry(parent_entry_id);
        self.dirty = true;
    }

    /// 轮次或工具条目完成落盘后重置未落盘文本并记录边界事件。
    pub(super) fn reset_after_turn(&mut self, parent_entry_id: Option<String>) {
        self.checkpoint.reset_after_turn(parent_entry_id);
        self.dirty = true;
    }

    /// 距离下次文本检查点是否已达到节流间隔。
    pub(super) fn checkpoint_due(&self, now: Instant) -> bool {
        self.dirty && now.duration_since(self.last_checkpoint_at) >= TEXT_CHECKPOINT_INTERVAL
    }

    /// 立即写入当前脏检查点。
    pub(super) async fn flush(&mut self) -> Result<(), AiError> {
        if !self.dirty {
            return Ok(());
        }
        let snapshot = self.checkpoint.clone();
        self.recorder.save_run_checkpoint(snapshot).await?;
        self.dirty = false;
        self.last_checkpoint_at = Instant::now();
        Ok(())
    }

    /// 记录进入最终结算阶段并立即落盘。
    pub(super) async fn mark_settlement(&mut self) -> Result<(), AiError> {
        self.record_event(RunJournalEventKind::SettlementStarted);
        self.flush().await
    }

    /// 正常终态或已结算后清理检查点，避免下次启动被误认为中断运行。
    pub(super) async fn clear(&self) -> Result<(), AiError> {
        self.recorder
            .remove_run_checkpoint(self.checkpoint.run_id.clone())
            .await
    }

    /// 当前检查点所属运行 ID。
    pub(super) fn run_id(&self) -> &str {
        &self.checkpoint.run_id
    }
}
