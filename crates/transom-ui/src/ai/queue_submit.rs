//! 运行提交与投递确认：乐观用户消息、确认超时、节点核对与草稿恢复。

use std::time::Duration;

use gpui_kit::*;
use transom_core::{
    AiCommand, AiHostTargetDto, AiPromptRequest, AiPromptTargetKind, AiRunStage, AppCommand,
    HostProtection, TabId,
};

use super::actions_terminal::collect_mentioned_scope_tabs;
use super::attachments::{ComposerAttachment, pack_attachments_for_request};
use super::queue::{MAX_LOCAL_QUEUED_ITEMS, PendingPromptDelivery, QueueItemStatus, QueuedPrompt};
use super::state::{UiChatImage, UiChatItem, UserMessageDelivery};
use super::view::AiAssistantView;

/// 提交后等待节点启动确认的超时时间。
const PROMPT_ACK_TIMEOUT: Duration = Duration::from_secs(8);

impl AiAssistantView {
    /// 发送提问；返回 `false` 表示输入未被消费（草稿仍在输入区）。
    pub(in crate::app::ai) fn send_prompt_text(
        &mut self,
        raw_prompt: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let prompt = raw_prompt.trim().to_owned();
        if self.state.active_run_is_current() {
            if !prompt.is_empty() || !self.state.composer.pending_attachments.is_empty() {
                return self.handle_running_message(prompt, cx);
            }
            return false;
        }
        if let Err(error) = super::composer::attachment_budget::validate_attachment_budget(
            &self.state.composer.pending_attachments,
        ) {
            self.state.view.status_error = Some(error.user_message());
            cx.notify();
            return false;
        }
        let attachments = std::mem::take(&mut self.state.composer.pending_attachments);
        if prompt.is_empty() && attachments.is_empty() {
            return false;
        }
        let mut draft = QueuedPrompt::waiting(prompt, attachments);
        if draft.prompt.is_empty() {
            draft.prompt = rust_i18n::t!("ai.analyze_attachments_prompt").to_string();
        }
        self.state.run.queue_paused_by_cancel = false;
        self.message_stream
            .update(cx, |stream, cx| stream.reset_and_scroll_bottom(cx));
        self.submit_prompt_draft(draft, cx)
    }

    /// 当前本地待投递消息总数（队列、中断待发与在途未确认草稿）。
    pub(in crate::app::ai) fn pending_local_prompt_count(&self) -> usize {
        let pending_delivery = usize::from(
            self.state
                .current_run()
                .is_some_and(|run| run.pending_delivery.is_some()),
        );
        let interrupt = usize::from(self.state.run.pending_interrupt_send.is_some());
        self.state
            .run
            .queued_messages
            .len()
            .saturating_add(pending_delivery)
            .saturating_add(interrupt)
    }

    /// 当前是否还能继续缓存新的本地待投递消息。
    pub(in crate::app::ai) fn can_queue_local_prompt(&self) -> bool {
        self.pending_local_prompt_count() < MAX_LOCAL_QUEUED_ITEMS
    }

    /// 真正打包附件并提交一份草稿到控制平面命令通道。
    pub(in crate::app::ai) fn submit_prompt_draft(
        &mut self,
        mut draft: QueuedPrompt,
        cx: &mut Context<Self>,
    ) -> bool {
        if draft
            .attachments
            .iter()
            .any(|attachment| matches!(attachment, ComposerAttachment::Image { .. }))
            && !self.image_input_allowed()
        {
            let reason = rust_i18n::t!("ai.image_input_unsupported_acp").to_string();
            draft.status = QueueItemStatus::SendFailed {
                reason: reason.clone(),
            };
            self.state.run.queued_messages.push(draft);
            self.state.view.status_error = Some(reason);
            cx.notify();
            return true;
        }
        let packed = match pack_attachments_for_request(&draft.attachments) {
            Ok(packed) => packed,
            Err(error) => {
                let reason = error.user_message();
                draft.status = QueueItemStatus::SendFailed {
                    reason: reason.clone(),
                };
                self.state.run.queued_messages.push(draft);
                self.state.view.status_error = Some(reason);
                cx.notify();
                return true;
            }
        };
        let images_base64 = packed.images;
        let attachment_text = packed.text;
        if draft.prompt.is_empty() && images_base64.is_empty() && attachment_text.is_none() {
            return false;
        }
        if draft.prompt.is_empty() {
            draft.prompt = rust_i18n::t!("ai.analyze_attachments_prompt").to_string();
        }
        let ui_images: Vec<UiChatImage> = draft
            .attachments
            .iter()
            .filter_map(|att| match att {
                ComposerAttachment::Image { base64, thumb, .. } => Some(UiChatImage {
                    base64: base64.clone(),
                    thumb: thumb.clone(),
                }),
                _ => None,
            })
            .collect();
        let primary_tab = self
            .state
            .conversation
            .active_session
            .as_ref()
            .map(|s| s.tab_id);
        for tid in collect_mentioned_scope_tabs(
            &draft.prompt,
            &self.state.conversation.connected_sessions,
            primary_tab,
        ) {
            self.state.conversation.extra_scope_tabs.insert(tid);
        }
        let run_id = uuid::Uuid::new_v4().to_string();
        let local_item_id = format!("local-u-{run_id}");
        let effective_model_id = if let Some(acp_id) = &self.state.config.active_acp_agent_id {
            self.state
                .config
                .settings
                .acp_agents
                .iter()
                .find(|a| &a.id == acp_id)
                .map(|a| format!("acp:{}", a.default_model))
                .unwrap_or_else(|| self.state.config.selected_model_id.clone())
        } else {
            self.state.config.selected_model_id.clone()
        };
        let req = AiPromptRequest {
            run_id: run_id.clone(),
            conversation_id: self.state.conversation.active_conversation_id.clone(),
            tab_id: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.tab_id),
            session_id: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.session_id),
            target_kind: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.prompt_target_kind())
                .unwrap_or(AiPromptTargetKind::Global),
            host_name: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.host_name.clone()),
            login: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.login.clone()),
            platform: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.platform.clone()),
            protection: self
                .state
                .conversation
                .active_session
                .as_ref()
                .map(|s| s.protection)
                .unwrap_or(HostProtection::Normal),
            model_id: effective_model_id,
            effort: if let Some(agent) = self.active_acp_agent() {
                agent.default_effort
            } else {
                self.state
                    .config
                    .selected_effort
                    .map(|e| e.as_str().to_owned())
            },
            prompt: draft.prompt.clone(),
            images_base64,
            attachment_text,
            extra_hosts: self.collect_request_extra_hosts(),
            acp_agent_id: self.state.config.active_acp_agent_id.clone(),
            plan_mode: false,
        };
        if let Err(err) = self
            .command_tx
            .try_send(AppCommand::Ai(Box::new(AiCommand::SendPrompt(Box::new(
                req,
            )))))
        {
            let reason =
                rust_i18n::t!("ai.command_send_failed", error = err.to_string()).to_string();
            draft.status = QueueItemStatus::SendFailed {
                reason: reason.clone(),
            };
            self.state.run.queued_messages.push(draft);
            self.state.run.active_stage = None;
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.send_failed", error = err.to_string()).to_string());
            self.sync_message_stream(false, false, cx);
            cx.notify();
            return true;
        }
        let user_item = UiChatItem::UserText {
            id: local_item_id.clone(),
            text: draft.prompt.clone(),
            images: ui_images,
            timestamp: Some(chrono::Utc::now()),
            delivery: UserMessageDelivery::Submitted,
        };
        self.message_stream.update(cx, |stream, cx| {
            stream.push_item(user_item, cx);
        });
        self.state.view.clear_status();
        self.state.run.active_stage = Some(AiRunStage::PreparingContext);
        self.state.begin_run(
            run_id.clone(),
            self.state.conversation.active_conversation_id.clone(),
        );
        if let Some(run) = self.state.run_by_id_mut(&run_id) {
            run.pending_delivery = Some(PendingPromptDelivery {
                draft,
                local_item_id,
                ack_timed_out: false,
                probe_request_id: None,
                last_probe_active: None,
            });
        }
        let timeout_run_id = run_id.clone();
        self.tasks.prompt_ack_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PROMPT_ACK_TIMEOUT).await;
            let _ = this.update(cx, |this, cx| {
                this.handle_prompt_ack_timeout(&timeout_run_id, cx);
            });
        }));
        self.sync_message_stream(true, true, cx);
        cx.notify();
        true
    }

    fn collect_request_extra_hosts(&self) -> Vec<AiHostTargetDto> {
        let mut hosts: Vec<AiHostTargetDto> = self
            .state
            .conversation
            .connected_sessions
            .iter()
            .filter(|s| self.state.conversation.extra_scope_tabs.contains(&s.tab_id))
            .map(|s| AiHostTargetDto {
                tab_id: s.tab_id,
                session_id: s.session_id,
                host_name: s.host_name.clone(),
                login: s.login.clone(),
                platform: s.platform.clone(),
                protection: s.protection,
            })
            .collect();
        let primary_sid = self
            .state
            .conversation
            .active_session
            .as_ref()
            .map(|s| s.session_id);
        for sid in &self.state.conversation.extra_scope_sessions {
            if Some(*sid) == primary_sid || hosts.iter().any(|h| h.session_id == *sid) {
                continue;
            }
            if let Some(c) = self.state.composer.mention_candidates.iter().find(|c| {
                matches!(
                    c.kind,
                    super::mention_menu::AiMentionKind::SshHost {
                        connected: false,
                        session_id,
                    } if session_id == *sid
                )
            }) {
                hosts.push(AiHostTargetDto {
                    tab_id: TabId::new(),
                    session_id: *sid,
                    host_name: c.label.clone(),
                    login: c.detail.clone(),
                    platform: "linux".to_owned(),
                    protection: HostProtection::Normal,
                });
            }
        }
        hosts
    }

    /// 投递确认超时：仅标记未知并提示核对，不自动重发。
    fn handle_prompt_ack_timeout(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(run) = self.state.run_by_id_mut(run_id) else {
            return;
        };
        let Some(delivery) = run.pending_delivery.as_mut() else {
            return;
        };
        if delivery.ack_timed_out {
            return;
        }
        delivery.ack_timed_out = true;
        let local_item_id = delivery.local_item_id.clone();
        self.message_stream.update(cx, |stream, cx| {
            stream.set_user_delivery(&local_item_id, UserMessageDelivery::Unknown, cx);
        });
        self.sync_message_stream(false, false, cx);
        cx.notify();
    }

    /// 发起对在途未知投递的节点存在性核对。
    pub(in crate::app::ai) fn probe_pending_delivery(
        &mut self,
        run_id: &str,
        cx: &mut Context<Self>,
    ) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let Some(run) = self.state.run_by_id_mut(run_id) else {
            return;
        };
        let Some(delivery) = run.pending_delivery.as_mut() else {
            return;
        };
        delivery.probe_request_id = Some(request_id.clone());
        if !self.send_ai_command(
            AiCommand::ProbeRun {
                request_id: request_id.clone(),
                run_id: run_id.to_owned(),
            },
            cx,
        ) && let Some(delivery) = self
            .state
            .run_by_id_mut(run_id)
            .and_then(|run| run.pending_delivery.as_mut())
        {
            delivery.probe_request_id = None;
        }
        cx.notify();
    }

    /// 处理节点核对结果：活动则确认已接收；否则撤回本地乐观运行并保留失败草稿。
    pub(in crate::app::ai) fn handle_run_state_probed(
        &mut self,
        request_id: &str,
        run_id: &str,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.state.run_by_id_mut(run_id) else {
            return;
        };
        let Some(delivery) = run.pending_delivery.as_mut() else {
            return;
        };
        if delivery.probe_request_id.as_deref() != Some(request_id) {
            return;
        }
        if active {
            let local_item_id = delivery.local_item_id.clone();
            run.pending_delivery = None;
            self.message_stream.update(cx, |stream, cx| {
                stream.set_user_delivery(&local_item_id, UserMessageDelivery::Accepted, cx);
            });
            self.sync_message_stream(false, false, cx);
            cx.notify();
            return;
        }
        let Some(delivery) = self
            .state
            .run_by_id_mut(run_id)
            .and_then(|run| run.pending_delivery.take())
        else {
            return;
        };
        let local_item_id = delivery.local_item_id;
        let mut draft = delivery.draft;
        draft.status = QueueItemStatus::SendFailed {
            reason: rust_i18n::t!("ai.queue_probe_not_active").to_string(),
        };
        self.state.finish_run(run_id);
        self.state.run.background_streams.remove(run_id);
        self.message_stream.update(cx, |stream, cx| {
            stream.remove_item_by_id(&local_item_id, cx);
        });
        self.state.run.queued_messages.push(draft);
        let has_active = self.state.active_run_is_current();
        self.sync_message_stream(!has_active, false, cx);
        if !has_active {
            self.maybe_drain_queue_after_finish(false, cx);
        }
        cx.notify();
    }
}
