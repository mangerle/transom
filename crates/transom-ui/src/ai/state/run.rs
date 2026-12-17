//! AI 面板多对话并发运行状态机与事件归属判断。
//!
//! 设计原理（Why）：
//! - 以 `active_runs: Vec<ActiveAiRun>` 替代单槽位，使不同对话可同时并发运行；
//! - 运行身份与当前面板视图分离：流式事件根据 `run_id` / `conversation_id` 路由到
//!   当前可见流或后台 `background_streams` 缓冲，确保多对话互不污染且切回无断层。

use std::time::Instant;

use transom_core::{AiAppEvent, AiRunState, AiRunStateMachine};

use super::ActiveAiRun;
use super::AiPanelState;

impl AiPanelState {
    /// 切回后台对话时恢复其轮次上限暂停状态。
    pub(crate) fn restore_background_pause(&mut self, conversation_id: &str) {
        self.view.status_paused = self.run.background_run_paused.remove(conversation_id);
        self.view.status_cancelled = self.run.background_run_cancelled.remove(conversation_id);
    }

    /// 丢弃后台对话的暂停状态，并确保当前视图不误显示可继续按钮。
    pub(crate) fn discard_background_pause(&mut self, conversation_id: &str) {
        self.run.background_run_paused.remove(conversation_id);
        self.run.background_run_cancelled.remove(conversation_id);
        self.view.status_paused = false;
        self.view.status_cancelled = false;
    }

    /// 当前是否存在任意活动运行（含后台运行）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn has_active_run(&self) -> bool {
        !self.run.active_runs.is_empty()
    }

    /// 返回当前可见对话正在进行的运行（若存在且未脱离）。
    pub(crate) fn current_run(&self) -> Option<&ActiveAiRun> {
        self.run.active_runs.iter().find(|run| {
            !run.detached
                && run
                    .conversation_id
                    .as_deref()
                    .is_none_or(|conversation_id| self.conversation_is_current(conversation_id))
        })
    }

    /// 返回当前可见对话正在进行的运行的可变引用。
    pub(crate) fn current_run_mut(&mut self) -> Option<&mut ActiveAiRun> {
        let active_conv = self.conversation.active_conversation_id.clone();
        self.run.active_runs.iter_mut().find(|run| {
            !run.detached
                && run
                    .conversation_id
                    .as_deref()
                    .is_none_or(|cid| active_conv.as_deref() == Some(cid))
        })
    }

    /// 活动运行是否属于当前正在查看的对话。
    pub(crate) fn active_run_is_current(&self) -> bool {
        self.current_run().is_some()
    }

    /// 按运行 ID 查找活动运行。
    pub(crate) fn run_by_id(&self, run_id: &str) -> Option<&ActiveAiRun> {
        self.run.active_runs.iter().find(|run| run.run_id == run_id)
    }

    /// 按运行 ID 查找活动运行（可变）。
    pub(crate) fn run_by_id_mut(&mut self, run_id: &str) -> Option<&mut ActiveAiRun> {
        self.run
            .active_runs
            .iter_mut()
            .find(|run| run.run_id == run_id)
    }

    /// 按对话 ID 查找活动运行。
    pub(crate) fn run_for_conversation(&self, conv_id: &str) -> Option<&ActiveAiRun> {
        self.run
            .active_runs
            .iter()
            .find(|run| run.conversation_id.as_deref() == Some(conv_id))
    }

    /// 判断指定对话是否正在运行。
    pub(crate) fn is_conversation_running(&self, conv_id: &str) -> bool {
        self.run_for_conversation(conv_id).is_some()
    }

    /// 脱离或重新挂载当前正在运行的会话视图：
    /// 切回正在运行的对话时恢复挂载；其余仍在运行的对话标记为脱离。
    pub(crate) fn sync_run_attachment(&mut self, conv_id: &str) {
        for run in &mut self.run.active_runs {
            run.detached = run.conversation_id.as_deref() != Some(conv_id);
        }
    }

    /// 脱离当前正在运行的会话视图（新建空白对话时调用）。
    pub(crate) fn detach_active_run(&mut self) {
        for run in &mut self.run.active_runs {
            run.detached = true;
        }
    }

    /// 当前对话中运行的主键。
    pub(crate) fn current_run_id(&self) -> Option<&str> {
        self.current_run().map(|run| run.run_id.as_str())
    }

    /// 当前对话运行已耗时。
    pub(crate) fn current_run_started_at(&self) -> Option<Instant> {
        self.current_run().map(|run| run.started_at)
    }

    /// 记录本地已成功投递的新运行（同对话或同 run_id 的残留运行会被替换）。
    pub(crate) fn begin_run(&mut self, run_id: String, conversation_id: Option<String>) {
        self.run.active_runs.retain(|run| {
            run.run_id != run_id
                && conversation_id
                    .as_deref()
                    .is_none_or(|cid| run.conversation_id.as_deref() != Some(cid))
        });
        self.run.active_runs.push(ActiveAiRun {
            run_id,
            conversation_id,
            started_at: Instant::now(),
            state: AiRunStateMachine::new(AiRunState::Accepted),
            detached: false,
            active_plan: None,
            active_stage: None,
            pending_delivery: None,
            queued_messages: Vec::new(),
            queue_paused_by_cancel: false,
            pending_interrupt_send: None,
            active_model_name: self.active_model_name(),
        });
    }

    /// 将控制平面确认的会话 ID 绑定到本地运行。
    pub(crate) fn bind_run(&mut self, run_id: &str, conversation_id: &str) {
        if let Some(run) = self.run_by_id_mut(run_id) {
            run.conversation_id = Some(conversation_id.to_owned());
            run.started_at = Instant::now();
            run.state = AiRunStateMachine::new(AiRunState::Accepted);
        }
    }

    /// 请求取消当前可见运行，但在收到 `RunFinished` 前保留运行身份。
    pub(crate) fn request_current_run_cancel(&mut self) -> Option<String> {
        let run = self.current_run_mut()?;
        match run.state.begin_cancel() {
            Ok(true) => Some(run.run_id.clone()),
            Ok(false) => None,
            Err(err) => {
                log::warn!("请求取消 AI 运行失败（run_id: {}）: {err}", run.run_id);
                None
            }
        }
    }

    /// 判断事件是否应更新当前可见的消息流视图（而非后台流缓冲）。
    pub(crate) fn event_targets_current_view(&self, event: &AiAppEvent) -> bool {
        match event {
            AiAppEvent::RunStarted {
                run_id,
                conversation_id,
                ..
            } => {
                self.run_by_id(run_id).is_some_and(|run| !run.detached)
                    && self
                        .conversation
                        .active_conversation_id
                        .as_deref()
                        .is_none_or(|cid| cid == conversation_id)
            }
            AiAppEvent::TextDelta {
                run_id,
                conversation_id,
                ..
            }
            | AiAppEvent::ReasoningDelta {
                run_id,
                conversation_id,
                ..
            }
            | AiAppEvent::TurnEnd {
                run_id,
                conversation_id,
                ..
            }
            | AiAppEvent::RunFinished {
                run_id,
                conversation_id,
                ..
            }
            | AiAppEvent::StageChanged {
                run_id,
                conversation_id,
                ..
            }
            | AiAppEvent::RunStateChanged {
                run_id,
                conversation_id,
                ..
            } => self.run_event_is_visible(run_id, conversation_id),
            AiAppEvent::ToolCard(dto) => {
                if dto.run_id.is_empty() {
                    self.conversation_is_current(&dto.conversation_id)
                } else {
                    self.run_event_is_visible(&dto.run_id, &dto.conversation_id)
                }
            }
            _ => true,
        }
    }

    /// 在收到对应终态时清除运行。
    pub(crate) fn finish_run(&mut self, run_id: &str) -> bool {
        let before = self.run.active_runs.len();
        self.run.active_runs.retain(|run| run.run_id != run_id);
        self.run.active_runs.len() < before
    }

    pub(super) fn conversation_is_current(&self, conversation_id: &str) -> bool {
        self.conversation.active_conversation_id.as_deref() == Some(conversation_id)
    }

    pub(crate) fn run_is_active(&self, run_id: &str) -> bool {
        self.run.active_runs.iter().any(|run| run.run_id == run_id)
    }

    pub(crate) fn run_event_is_visible(&self, run_id: &str, conversation_id: &str) -> bool {
        self.run_is_active(run_id) && self.conversation_is_current(conversation_id)
    }

    /// 判断事件是否属于任意已登记的活动运行或当前对话，防止已取消/陈旧运行污染面板。
    pub(crate) fn accepts_event(&self, event: &AiAppEvent) -> bool {
        match event {
            AiAppEvent::RunStarted {
                run_id,
                conversation_id,
                ..
            } => self.run_is_active(run_id) || !self.is_conversation_running(conversation_id),
            AiAppEvent::RunFinished { run_id, .. }
            | AiAppEvent::TerminalHandoffRequested { run_id, .. } => self.run_is_active(run_id),
            AiAppEvent::TextDelta { run_id, .. }
            | AiAppEvent::ReasoningDelta { run_id, .. }
            | AiAppEvent::TurnEnd { run_id, .. }
            | AiAppEvent::PlanUpdated { run_id, .. }
            | AiAppEvent::StageChanged { run_id, .. }
            | AiAppEvent::RunStateChanged { run_id, .. } => self.run_is_active(run_id),
            AiAppEvent::ToolCard(dto) => {
                if dto.run_id.is_empty() {
                    self.conversation_is_current(&dto.conversation_id)
                } else {
                    self.run_is_active(&dto.run_id)
                }
            }
            AiAppEvent::ApprovalRequested(dto) => {
                dto.owner_run_id == "mcp-external"
                    || self.run_is_active(&dto.owner_run_id)
                    || self.run.managed_tasks.iter().any(|task| {
                        task.dto.task_id == dto.run_id
                            && task.dto.status == transom_core::AiManagedTaskStatus::Running
                    })
            }
            AiAppEvent::RunStateProbed { .. }
            | AiAppEvent::GoalUpdated { .. }
            | AiAppEvent::GoalsLoaded { .. }
            | AiAppEvent::GoalActionFailed { .. }
            | AiAppEvent::ConversationBranchSwitched { .. }
            | AiAppEvent::ConversationForked { .. }
            | AiAppEvent::ConversationForkFailed { .. }
            | AiAppEvent::ConversationResourcesLoaded { .. }
            | AiAppEvent::ConversationResourcesUpdated { .. }
            | AiAppEvent::ApprovalGrantsLoaded { .. }
            | AiAppEvent::ResourceDiagnosticsLoaded { .. }
            | AiAppEvent::ResourceDetailLoaded { .. } => true,
            AiAppEvent::ContextCompacted {
                conversation_id, ..
            }
            | AiAppEvent::ConversationRolledBack {
                conversation_id, ..
            }
            | AiAppEvent::SubagentCompleted {
                conversation_id, ..
            } => {
                self.conversation_is_current(conversation_id)
                    || self.is_conversation_running(conversation_id)
            }
            AiAppEvent::InlineCommandResult { .. }
            | AiAppEvent::TerminalContextRequested { .. }
            | AiAppEvent::AppActionRequested { .. }
            | AiAppEvent::ModelsDiscovered { .. }
            | AiAppEvent::ConnectionTested { .. }
            | AiAppEvent::AcpInstallStatus { .. }
            | AiAppEvent::AcpModelsProbed { .. }
            | AiAppEvent::ManagedTaskStarted(_)
            | AiAppEvent::ManagedTaskOutput { .. }
            | AiAppEvent::ManagedTaskFinished { .. }
            | AiAppEvent::SettingsSnapshot { .. }
            | AiAppEvent::SettingsSaved { .. } => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AiPanelState;

    #[test]
    fn sync_run_attachment_reattaches_when_switching_back_to_running_conversation() {
        let mut state = AiPanelState::default();
        state.conversation.active_conversation_id = Some("conv-running".to_owned());
        state.begin_run("run-1".to_owned(), Some("conv-running".to_owned()));
        assert!(state.active_run_is_current());

        // 切换到其他对话时脱离
        state.conversation.active_conversation_id = Some("conv-other".to_owned());
        state.sync_run_attachment("conv-other");
        assert!(!state.active_run_is_current());

        // 切回原运行对话时自动重新挂载
        state.conversation.active_conversation_id = Some("conv-running".to_owned());
        state.sync_run_attachment("conv-running");
        assert!(state.active_run_is_current());
    }

    #[test]
    fn multiple_conversations_can_run_concurrently_without_blocking() {
        let mut state = AiPanelState::default();
        state.conversation.active_conversation_id = Some("conv-a".to_owned());
        state.begin_run("run-a".to_owned(), Some("conv-a".to_owned()));

        state.conversation.active_conversation_id = Some("conv-b".to_owned());
        state.sync_run_attachment("conv-b");
        state.begin_run("run-b".to_owned(), Some("conv-b".to_owned()));

        assert!(state.is_conversation_running("conv-a"));
        assert!(state.is_conversation_running("conv-b"));
        assert_eq!(state.current_run_id(), Some("run-b"));

        // 完成 run-a 不影响正在运行的 run-b
        assert!(state.finish_run("run-a"));
        assert!(!state.is_conversation_running("conv-a"));
        assert!(state.is_conversation_running("conv-b"));
        assert_eq!(state.current_run_id(), Some("run-b"));
    }
}
