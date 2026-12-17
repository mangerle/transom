//! 运行中消息队列：优先级调整、立即发送、编辑撤回与自动出队动作。

use gpui_kit::*;
use transom_ai_contracts::RunningMessageBehavior;
use transom_core::{AiCommand, AiRunStage, AppCommand};

use super::queue::{
    MAX_LOCAL_QUEUED_ITEMS, QueueItemStatus, QueuedPrompt, move_queue_item_down,
    move_queue_item_up, next_waiting_queue_index,
};
use super::view::AiAssistantView;

impl AiAssistantView {
    /// 当运行中发送消息时，按设置项选择排队、中途引导或打断立即发送。
    pub(in crate::app::ai) fn handle_running_message(
        &mut self,
        prompt: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Err(error) = super::composer::attachment_budget::validate_attachment_budget(
            &self.state.composer.pending_attachments,
        ) {
            self.state.view.status_error = Some(error.user_message());
            cx.notify();
            return false;
        }
        match self.state.config.settings.running_message_behavior {
            RunningMessageBehavior::Queue => {
                if !self.can_queue_local_prompt() {
                    self.report_queue_full(cx);
                    return false;
                }
                let attachments = std::mem::take(&mut self.state.composer.pending_attachments);
                self.state.run.queue_paused_by_cancel = false;
                self.state
                    .run
                    .queued_messages
                    .push(QueuedPrompt::waiting(prompt, attachments));
                cx.notify();
                true
            }
            RunningMessageBehavior::Steer
                if !self.state.composer.pending_attachments.is_empty() =>
            {
                if !self.can_queue_local_prompt() {
                    self.report_queue_full(cx);
                    return false;
                }
                let attachments = std::mem::take(&mut self.state.composer.pending_attachments);
                self.state.run.queue_paused_by_cancel = false;
                self.state.run.active_stage = Some(AiRunStage::Notice {
                    text: rust_i18n::t!("ai.steer_attachment_queued").to_string(),
                });
                self.state
                    .run
                    .queued_messages
                    .push(QueuedPrompt::waiting(prompt, attachments));
                cx.notify();
                true
            }
            RunningMessageBehavior::Steer => {
                if !self.can_queue_local_prompt() {
                    self.report_queue_full(cx);
                    return false;
                }
                let Some(run_id) = self.state.current_run_id().map(str::to_owned) else {
                    return false;
                };
                if !self.send_ai_command(
                    AiCommand::SteerRun {
                        run_id,
                        message: prompt.clone(),
                    },
                    cx,
                ) {
                    let reason = rust_i18n::t!("ai.steer_send_failed").to_string();
                    self.retain_send_failed_draft(prompt, reason, cx);
                    return true;
                }
                self.state.run.active_stage = Some(AiRunStage::Notice {
                    text: rust_i18n::t!("ai.steer_injected").to_string(),
                });
                cx.notify();
                true
            }
            RunningMessageBehavior::Interrupt => {
                if !self.can_queue_local_prompt() {
                    self.report_queue_full(cx);
                    return false;
                }
                let attachments = std::mem::take(&mut self.state.composer.pending_attachments);
                self.state.run.queue_paused_by_cancel = false;
                self.state.run.pending_interrupt_send =
                    Some(QueuedPrompt::waiting(prompt, attachments));
                self.cancel_running(cx);
                true
            }
        }
    }

    fn report_queue_full(&mut self, cx: &mut Context<Self>) {
        self.state.view.status_error =
            Some(rust_i18n::t!("ai.queue_full_limit", limit = MAX_LOCAL_QUEUED_ITEMS).to_string());
        cx.notify();
    }

    fn retain_send_failed_draft(&mut self, prompt: String, reason: String, cx: &mut Context<Self>) {
        let mut draft = QueuedPrompt::waiting(
            prompt,
            std::mem::take(&mut self.state.composer.pending_attachments),
        );
        draft.status = QueueItemStatus::SendFailed { reason };
        self.state.run.queued_messages.push(draft);
        cx.notify();
    }

    pub(in crate::app::ai) fn send_queued_now(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(pos) = self
            .state
            .run
            .queued_messages
            .iter()
            .position(|q| q.id == id)
        else {
            return;
        };
        let item = self.state.run.queued_messages.remove(pos);
        self.state.run.queue_paused_by_cancel = false;
        if self.state.active_run_is_current() {
            self.state.run.pending_interrupt_send = Some(item);
            self.cancel_running(cx);
        } else {
            self.dispatch_queued_item(item, cx);
        }
    }

    pub(in crate::app::ai) fn edit_queued_item(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self
            .state
            .run
            .queued_messages
            .iter()
            .position(|q| q.id == id)
        else {
            return;
        };
        let item = self.state.run.queued_messages.remove(pos);
        self.state.composer.pending_attachments = item.attachments;
        self.composer_input
            .update(cx, |s, cx| s.set_value(item.prompt, window, cx));
        cx.notify();
    }

    pub(in crate::app::ai) fn remove_queued_item(&mut self, id: &str, cx: &mut Context<Self>) {
        self.state.run.queued_messages.retain(|q| q.id != id);
        cx.notify();
    }

    pub(in crate::app::ai) fn move_queued_item(
        &mut self,
        id: &str,
        up: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = if up {
            move_queue_item_up(&mut self.state.run.queued_messages, id)
        } else {
            move_queue_item_down(&mut self.state.run.queued_messages, id)
        };
        if changed {
            cx.notify();
        }
    }

    pub(in crate::app::ai) fn dispatch_queued_item(
        &mut self,
        item: QueuedPrompt,
        cx: &mut Context<Self>,
    ) {
        let _ = self.submit_prompt_draft(item, cx);
    }

    pub(in crate::app::ai) fn maybe_drain_queue_after_finish(
        &mut self,
        cancelled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(interrupt_item) = self.state.run.pending_interrupt_send.take() {
            self.dispatch_queued_item(interrupt_item, cx);
            return;
        }
        if cancelled || self.state.run.queue_paused_by_cancel {
            return;
        }
        if let Some(index) = next_waiting_queue_index(&self.state.run.queued_messages) {
            let next = self.state.run.queued_messages.remove(index);
            self.dispatch_queued_item(next, cx);
        }
    }

    pub(in crate::app::ai) fn set_running_message_behavior(
        &mut self,
        behavior: RunningMessageBehavior,
        cx: &mut Context<Self>,
    ) {
        self.state.config.settings.running_message_behavior = behavior;
        self.persist_settings_reported(cx);
    }

    pub(in crate::app::ai) fn cancel_running(&mut self, cx: &mut Context<Self>) {
        if self
            .state
            .current_run()
            .is_some_and(|run| run.state.current() == transom_core::AiRunState::Cancelling)
        {
            return;
        }
        if let Some(run_id) = self.state.request_current_run_cancel() {
            if self.state.run.pending_interrupt_send.is_none() {
                self.state.run.queue_paused_by_cancel = true;
            }
            self.send_cancel_run_command(run_id);
            self.sync_message_stream(false, false, cx);
        }
        cx.notify();
    }

    /// 停止当前在后台其他对话中运行中的任务。
    fn send_cancel_run_command(&mut self, run_id: String) {
        if let Err(err) = self
            .command_tx
            .try_send(AppCommand::Ai(Box::new(AiCommand::CancelRun { run_id })))
        {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.cancel_run_failed", error = err.to_string()).to_string());
        }
    }
}
