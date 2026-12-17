//! AI 助手面板会话与消息发送交互动作。

use super::state::{AiActivePopup, AiDrawerTab};
use super::view::AiAssistantView;
use gpui_kit::*;
use transom_core::{AiCommand, TabId};

mod common;

impl AiAssistantView {
    pub(super) fn delete_conversation(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        if !self.send_ai_command(
            AiCommand::DeleteConversation {
                conversation_id: conv_id.to_owned(),
            },
            cx,
        ) {
            return;
        }
        self.state
            .conversation
            .conversations
            .retain(|c| c.id != conv_id);
        self.state.conversation.view_states.remove(conv_id);
        self.state.conversation.goals.remove(conv_id);
        if self.state.conversation.active_conversation_id.as_deref() == Some(conv_id) {
            self.clear_conversation(cx);
        }
        cx.notify();
    }

    pub(super) fn set_conversation_archived(
        &mut self,
        conv_id: &str,
        archived: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.send_ai_command(
            AiCommand::SetConversationArchived {
                conversation_id: conv_id.to_owned(),
                archived,
            },
            cx,
        ) {
            return;
        }
        if let Some(conv) = self
            .state
            .conversation
            .conversations
            .iter_mut()
            .find(|c| c.id == conv_id)
        {
            conv.archived = archived;
        }
        cx.notify();
    }

    pub(super) fn start_editing_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.conversation.active_conversation_id.is_none() {
            return;
        }
        let cur = self
            .state
            .conversation
            .active_conversation_title
            .clone()
            .unwrap_or_default();
        self.editing_title = true;
        self.title_input.update(cx, |input, cx| {
            input.set_value(cur, window, cx);
            input.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn commit_title_edit(&mut self, cx: &mut Context<Self>) {
        if !self.editing_title {
            return;
        }
        self.editing_title = false;
        let next = self.title_input.read(cx).value().trim().to_owned();
        if let Some(cid) = self.state.conversation.active_conversation_id.clone()
            && !next.is_empty()
        {
            if !self.send_ai_command(
                AiCommand::RenameConversation {
                    conversation_id: cid.clone(),
                    title: next.clone(),
                },
                cx,
            ) {
                return;
            }
            self.state.conversation.active_conversation_title = Some(next.clone());
            if let Some(conv) = self
                .state
                .conversation
                .conversations
                .iter_mut()
                .find(|c| c.id == cid)
            {
                conv.title = next.clone();
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_extra_scope_tab(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if !self.state.conversation.extra_scope_tabs.remove(&tab_id) {
            self.state.conversation.extra_scope_tabs.insert(tab_id);
        }
        cx.notify();
    }

    pub(super) fn toggle_extra_scope_session(
        &mut self,
        session_id: transom_core::SessionId,
        cx: &mut Context<Self>,
    ) {
        if !self
            .state
            .conversation
            .extra_scope_sessions
            .remove(&session_id)
        {
            self.state
                .conversation
                .extra_scope_sessions
                .insert(session_id);
        }
        cx.notify();
    }

    pub(super) fn send_from_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer_input.read(cx).value().to_string();
        let trimmed = text.trim();
        if trimmed.is_empty() && self.state.composer.pending_attachments.is_empty() {
            return;
        }
        let combined = trimmed.to_owned();
        if combined == "/clear" {
            self.composer_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.last_composer_len = 0;
            self.state.view.active_popup = AiActivePopup::None;
            self.clear_conversation(cx);
            return;
        }
        if let Some(rest) = combined.strip_prefix("/compact") {
            self.composer_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.last_composer_len = 0;
            self.state.view.active_popup = AiActivePopup::None;
            self.compact_conversation(rest.trim().to_owned(), cx);
            return;
        }
        self.state.view.active_popup = AiActivePopup::None;
        if self.send_prompt_text(combined, cx) {
            self.composer_input
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            self.last_composer_len = 0;
        }
    }

    pub(super) fn clear_conversation(&mut self, cx: &mut Context<Self>) {
        self.editing_title = false;
        self.stash_current_run_context(cx);
        self.state.detach_active_run();
        self.state.conversation.active_conversation_id = None;
        self.state.conversation.active_conversation_title = None;
        self.message_stream.update(cx, |stream, cx| {
            stream.clear_items(cx);
        });
        self.state.conversation.metrics.reset_session();
        self.state.run.active_plan = None;
        self.state.run.active_stage = None;
        self.state.run.tasks_drawer_expanded = false;
        self.state.run.selected_task_id = None;
        self.state.run.queued_messages.clear();
        self.state.run.queue_paused_by_cancel = false;
        self.state.run.pending_interrupt_send = None;
        self.state.view.status_panel_expanded = true;
        self.state.reset_conversation_navigation();
        self.state.view.clear_status();
        self.state.view.drawer = AiDrawerTab::Chat;
        self.state.view.active_popup = AiActivePopup::None;
        self.choice_card.reset_selection();
        self.sync_message_stream(true, false, cx);
        cx.notify();
    }
}
