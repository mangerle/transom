//! AI 面板运行事件分发与当前对话路由。

use gpui_kit::*;
use transom_core::{AiAppEvent, AiCommand};

use super::AiPanelEvent;
use super::message_stream_types::{AiStatusBanner, MessageStreamEvent, MessageStreamSnapshot};
use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;

/// AI 面板主视图持有的后台异步任务槽位（覆盖式取消旧任务）。
#[derive(Default)]
pub(super) struct AiPanelTasks {
    pub(super) copy_reset: Option<Task<()>>,
    pub(super) attachment: Option<Task<()>>,
    pub(super) _init_load: Option<Task<()>>,
    pub(super) refresh_index: Option<Task<()>>,
    pub(super) conversation_load: Option<Task<()>>,
    pub(super) memory_load: Option<Task<()>>,
    pub(super) view_state_save: Option<Task<()>>,
    pub(super) prompt_ack_timeout: Option<Task<()>>,
    pub(super) search: Option<Task<()>>,
    pub(super) branches: Option<Task<()>>,
}

impl AiAssistantView {
    /// 处理消息流实体冒泡的交互意图，避免主视图装配函数堆叠事件分支。
    pub(super) fn handle_message_stream_event(
        &mut self,
        event: &MessageStreamEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            MessageStreamEvent::ToggleCard(id) => self.toggle_card_id(id.clone(), cx),
            MessageStreamEvent::RollbackCheckpoint(entry_id) => {
                self.rollback_checkpoint(entry_id.clone(), cx);
            }
            MessageStreamEvent::SendQuickPrompt(prompt) => {
                self.prefill_quick_prompt(prompt, window, cx);
            }
            MessageStreamEvent::CopyText { key, text } => {
                self.copy_text_with_feedback(key.clone(), text.clone(), cx);
            }
            MessageStreamEvent::SendToTerminal(command) => {
                cx.emit(AiPanelEvent::SendToTerminalRequested {
                    command: command.clone(),
                });
            }
            MessageStreamEvent::SaveSnippet { name, command } => {
                cx.emit(AiPanelEvent::SaveSnippetRequested {
                    name: name.clone(),
                    command: command.clone(),
                });
            }
            MessageStreamEvent::RevertRemoteFile {
                host,
                target,
                backup,
            } => {
                self.send_ai_command(
                    AiCommand::RevertRemoteFile {
                        host_label: host.clone(),
                        target_path: target.clone(),
                        backup_path: backup.clone(),
                        conversation_id: self.state.conversation.active_conversation_id.clone(),
                    },
                    cx,
                );
            }
            MessageStreamEvent::JumpToTerminal(host_label) => {
                cx.emit(AiPanelEvent::JumpToTerminal {
                    host_label: host_label.clone(),
                });
            }
            MessageStreamEvent::SubagentAction { action, task_id } => {
                match action.as_str() {
                    "stop" => {
                        self.send_ai_command(
                            AiCommand::CancelManagedTask {
                                task_id: task_id.clone(),
                            },
                            cx,
                        );
                    }
                    "followup" => {
                        let msg = self.composer_input.read(cx).value().trim().to_owned();
                        if !msg.is_empty()
                            && self.send_ai_command(
                                AiCommand::SteerRun {
                                    run_id: task_id.clone(),
                                    message: msg,
                                },
                                cx,
                            )
                        {
                            self.composer_input
                                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
                            self.last_composer_len = 0;
                        }
                    }
                    _ => {}
                }
                cx.notify();
            }
            MessageStreamEvent::PreviewImage { title, base64 } => {
                self.open_image_preview(title.clone(), base64.clone(), cx);
            }
            MessageStreamEvent::ViewStateChanged => {
                self.schedule_view_state_persist(cx);
            }
            MessageStreamEvent::ContinueAfterPause => self.continue_after_pause(cx),
            MessageStreamEvent::StopCurrentRun => self.cancel_running(cx),
            MessageStreamEvent::RegenerateMessage(entry_id) => {
                self.regenerate_message(entry_id, cx);
            }
            MessageStreamEvent::ForkConversation(entry_id) => {
                self.fork_conversation(entry_id, cx);
            }
            MessageStreamEvent::GoalAction(action) => {
                self.handle_goal_action(action.clone(), window, cx);
            }
        }
    }

    /// 从轮次上限暂停状态继续当前任务，并为其分配一轮新的模型调用预算。
    pub(super) fn continue_after_pause(&mut self, cx: &mut Context<Self>) {
        if self.state.active_run_is_current() {
            return;
        }
        let prompt = rust_i18n::t!("ai.continue_after_pause_prompt").to_string();
        self.send_prompt_text(prompt, cx);
    }

    /// 将当前运行态元信息投影同步到独立的 [`MessageStreamView`] 实体（零消息列表克隆）。
    pub(super) fn sync_message_stream(
        &mut self,
        reset_scroll_lock: bool,
        scroll_to_bottom: bool,
        cx: &mut Context<Self>,
    ) {
        let active_acp = self.active_acp_agent().map(|agent| (agent.id, agent.name));
        let snap = MessageStreamSnapshot {
            is_running: self.state.active_run_is_current(),
            run_started_at: self.state.current_run_started_at(),
            active_stage: self.state.run.active_stage.clone(),
            run_state: self.state.current_run().map(|run| run.state.current()),
            status_banner: AiStatusBanner::resolve(
                self.state.view.status_error.as_deref(),
                self.state.view.status_paused,
                self.state.view.status_cancelled,
            ),
            copied_key: self.copied_key.clone(),
            has_active_terminal: self.state.conversation.active_session.is_some(),
            active_acp,
            managed_tasks: self.state.run.managed_tasks.clone(),
            goal: self.state.active_goal().cloned(),
        };
        self.message_stream.update(cx, |stream, cx| {
            stream.sync_snapshot(snap, reset_scroll_lock, scroll_to_bottom, cx);
        });
    }

    /// 切换或新建对话前，若当前对话正在运行中，则保存其计划、队列与流式模型到后台运行表。
    pub(super) fn stash_current_run_context(&mut self, cx: &mut Context<Self>) {
        let Some(prev_run_id) = self.state.current_run_id().map(str::to_owned) else {
            return;
        };
        let model = self.message_stream.update(cx, |s, cx| s.take_model(cx));
        self.state
            .run
            .background_streams
            .insert(prev_run_id.clone(), model);
        let plan = self.state.run.active_plan.take();
        let stage = self.state.run.active_stage.take();
        let queued = std::mem::take(&mut self.state.run.queued_messages);
        let paused = std::mem::take(&mut self.state.run.queue_paused_by_cancel);
        let interrupt = self.state.run.pending_interrupt_send.take();
        if let Some(run) = self.state.run_by_id_mut(&prev_run_id) {
            run.active_plan = plan;
            run.active_stage = stage;
            run.queued_messages = queued;
            run.queue_paused_by_cancel = paused;
            run.pending_interrupt_send = interrupt;
        }
    }

    /// 切回仍在运行中的对话时，从后台运行表恢复其计划、队列与流式消息模型；
    /// 返回是否已直接恢复内存流模型（若为 true 则无需再从磁盘覆盖）。
    pub(super) fn try_restore_running_context(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(run) = self.state.current_run().cloned() else {
            return false;
        };
        self.state.run.active_plan = run.active_plan;
        self.state.run.active_stage = run.active_stage;
        self.state.run.queued_messages = run.queued_messages;
        self.state.run.queue_paused_by_cancel = run.queue_paused_by_cancel;
        self.state.run.pending_interrupt_send = run.pending_interrupt_send;
        if let Some(model) = self.state.run.background_streams.remove(&run.run_id) {
            self.message_stream
                .update(cx, |stream, cx| stream.restore_model(model, cx));
            self.restore_running_conversation_view(cx);
            cx.notify();
            return true;
        }
        false
    }

    /// 处理控制平面推送的 AI 事件。
    pub(crate) fn handle_app_event(
        &mut self,
        event: AiAppEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.accepts_event(&event) {
            return;
        }
        if let AiAppEvent::RunStateProbed {
            request_id,
            run_id,
            active,
        } = &event
        {
            self.handle_run_state_probed(request_id, run_id, *active, cx);
            return;
        }
        // 高频流式增量仅局部刷新 MessageStreamView 实体或写入后台流缓冲，彻底隔离无关重绘。
        match &event {
            AiAppEvent::TextDelta {
                run_id,
                conversation_id,
                delta,
            } => {
                if self.state.run_event_is_visible(run_id, conversation_id) {
                    self.message_stream.update(cx, |stream, cx| {
                        stream.apply_streaming_delta(false, delta, cx);
                    });
                } else {
                    self.state
                        .run
                        .background_streams
                        .entry(run_id.clone())
                        .or_default()
                        .apply_streaming_delta(false, delta);
                }
                return;
            }
            AiAppEvent::ReasoningDelta {
                run_id,
                conversation_id,
                delta,
            } => {
                if self.state.run_event_is_visible(run_id, conversation_id) {
                    self.message_stream.update(cx, |stream, cx| {
                        stream.apply_streaming_delta(true, delta, cx);
                    });
                } else {
                    self.state
                        .run
                        .background_streams
                        .entry(run_id.clone())
                        .or_default()
                        .apply_streaming_delta(true, delta);
                }
                return;
            }
            _ => {}
        }

        let is_run_started = matches!(event, AiAppEvent::RunStarted { .. });
        let refresh_index = matches!(
            event,
            AiAppEvent::RunStarted { .. } | AiAppEvent::RunFinished { .. }
        );
        let finished_cancelled = match &event {
            AiAppEvent::RunFinished {
                cancelled,
                conversation_id,
                ..
            } if self.state.conversation.active_conversation_id.as_deref()
                == Some(conversation_id.as_str()) =>
            {
                Some(*cancelled)
            }
            _ => None,
        };
        let finished_conversation = match &event {
            AiAppEvent::RunFinished {
                conversation_id, ..
            } if self.state.conversation.active_conversation_id.as_deref()
                == Some(conversation_id.as_str()) =>
            {
                Some(conversation_id.clone())
            }
            _ => None,
        };
        let reload_conv = match &event {
            AiAppEvent::ConversationRolledBack {
                conversation_id, ..
            } => Some(conversation_id.clone()),
            _ => None,
        };
        let subagent_wake = match &event {
            AiAppEvent::SubagentCompleted {
                conversation_id,
                subagent_id,
                title,
                ok,
                summary,
            } if self.state.conversation.active_conversation_id.as_deref()
                == Some(conversation_id.as_str()) =>
            {
                let status = if *ok {
                    rust_i18n::t!("ai.subagent_done_ok").to_string()
                } else {
                    rust_i18n::t!("ai.subagent_done_err").to_string()
                };
                let id_note = if subagent_id.is_empty() {
                    String::new()
                } else {
                    format!(" (subagent_id: {subagent_id})")
                };
                Some(
                    rust_i18n::t!(
                        "ai.subagent_wake_notice",
                        title = title.as_str(),
                        id_note = id_note.as_str(),
                        status = status.as_str(),
                        summary = summary.as_str()
                    )
                    .to_string(),
                )
            }
            _ => None,
        };
        let models_discovered = matches!(event, AiAppEvent::ModelsDiscovered { .. });
        let event_run_id = match &event {
            AiAppEvent::RunStarted { run_id, .. }
            | AiAppEvent::TurnEnd { run_id, .. }
            | AiAppEvent::RunFinished { run_id, .. } => Some(run_id.as_str()),
            AiAppEvent::ToolCard(dto) if !dto.run_id.is_empty() => Some(dto.run_id.as_str()),
            _ => None,
        };
        let event_is_visible = self.state.event_targets_current_view(&event);
        let should_scroll_bottom = event_is_visible
            && matches!(
                event,
                AiAppEvent::RunFinished { .. }
                    | AiAppEvent::RunStarted { .. }
                    | AiAppEvent::TurnEnd { .. }
                    | AiAppEvent::ToolCard(_)
            );
        let active_model_name = self.state.active_model_name();
        let is_current_conv = matches!(
            &event,
            AiAppEvent::RunFinished { conversation_id, .. }
                if self.state.conversation.active_conversation_id.as_deref()
                    == Some(conversation_id.as_str())
        );
        if event_is_visible {
            self.message_stream.update(cx, |stream, cx| {
                stream.apply_app_event(&event, active_model_name, is_current_conv, cx);
            });
        } else if let Some(bg_run_id) = event_run_id {
            let bg_model = self
                .state
                .run_by_id(bg_run_id)
                .and_then(|r| r.active_model_name.clone())
                .or(active_model_name);
            self.state
                .run
                .background_streams
                .entry(bg_run_id.to_owned())
                .or_default()
                .apply_app_event(&event, bg_model, false);
        }
        let branch_switched = match &event {
            AiAppEvent::ConversationBranchSwitched {
                conversation_id,
                leaf_entry_id,
                error: None,
            } => Some((conversation_id.clone(), leaf_entry_id.clone())),
            _ => None,
        };
        let settings_saved_ok = matches!(&event, AiAppEvent::SettingsSaved { error: None, .. });
        let forked_conversation = match &event {
            AiAppEvent::ConversationForked {
                new_conversation_id,
                ..
            } => Some(new_conversation_id.clone()),
            _ => None,
        };
        let outcome = self.state.apply_app_event(event);
        if let Some(settings) = outcome.settings_snapshot {
            if let Err(err) = self.config_form.apply_settings(&settings, window, cx) {
                self.state.view.status_error =
                    Some(rust_i18n::t!("ai.load_config_failed", error = err).to_string());
            }
            let disabled = settings.disabled_skills.clone();
            self.skills_drawer.update(cx, |drawer, cx| {
                drawer.set_disabled_and_refresh(disabled, cx)
            });
            self.probe_active_acp_agent(cx);
        }
        self.sync_message_stream(is_run_started, should_scroll_bottom, cx);
        if models_discovered {
            self.sync_picker_from_discovered(cx);
        }
        if let Some(cid) = reload_conv {
            self.select_conversation(&cid, cx);
        }
        if refresh_index {
            let store = self.ai_store.clone();
            self.tasks.refresh_index = Some(cx.spawn(async move |this, cx| {
                let conversations =
                    spawn_blocking_local(move || store.list_all_conversations()).await;
                if this
                    .update(cx, |this, cx| {
                        match conversations {
                            Some(Ok(conversations)) => {
                                this.state.conversation.conversations = conversations
                            }
                            Some(Err(err)) => {
                                this.state.view.status_error = Some(
                                    rust_i18n::t!(
                                        "ai.load_local_data_failed",
                                        error = err.to_string()
                                    )
                                    .to_string(),
                                );
                            }
                            None => {
                                this.state.view.status_error =
                                    Some(rust_i18n::t!("ai.background_task_failed").to_string());
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    log::debug!("AI 会话索引刷新完成时视图已关闭，结果被丢弃");
                }
            }));
        }
        if let Some(cancelled) = finished_cancelled {
            self.maybe_drain_queue_after_finish(cancelled, cx);
        }
        if let Some(conversation_id) = finished_conversation {
            self.refresh_conversation_branches(conversation_id, cx);
        }
        if let Some((conversation_id, leaf_entry_id)) = branch_switched {
            self.reload_conversation_branch(&conversation_id, &leaf_entry_id, cx);
        }
        if let Some(new_conversation_id) = forked_conversation {
            self.refresh_conversations_and_select(new_conversation_id, cx);
        }
        if settings_saved_ok && self.state.view.drawer == super::state::AiDrawerTab::Resources {
            self.load_resources_panel(cx);
        }
        if let Some(wake_prompt) = subagent_wake {
            if !self.state.active_run_is_current() {
                self.send_prompt_text(wake_prompt, cx);
            } else {
                if self.can_queue_local_prompt() {
                    self.state
                        .run
                        .queued_messages
                        .push(super::queue::QueuedPrompt::waiting(wake_prompt, Vec::new()));
                } else {
                    self.state.view.status_error = Some(
                        rust_i18n::t!(
                            "ai.queue_full_limit",
                            limit = super::queue::MAX_LOCAL_QUEUED_ITEMS
                        )
                        .to_string(),
                    );
                }
            }
        }
        cx.notify();
    }
}
