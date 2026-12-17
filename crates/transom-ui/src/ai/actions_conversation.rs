//! AI 助手会话切换与历史读取动作。

use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;
use gpui_kit::*;

impl AiAssistantView {
    pub(super) fn select_conversation(&mut self, conv_id: &str, cx: &mut Context<Self>) {
        if self.state.conversation.active_conversation_id.as_deref() == Some(conv_id) {
            return;
        }
        self.editing_title = false;
        self.save_conversation_view_state(cx);
        self.stash_current_run_context(cx);
        self.state.conversation.load_seq = self.state.conversation.load_seq.wrapping_add(1);
        let load_seq = self.state.conversation.load_seq;
        self.state.conversation.active_conversation_id = Some(conv_id.to_owned());
        self.state.conversation.active_conversation_title = self
            .state
            .conversation
            .conversations
            .iter()
            .find(|c| c.id == conv_id)
            .map(|c| c.title.clone());
        self.state.conversation.metrics.reset_session();
        self.state.sync_run_attachment(conv_id);
        self.state.run.tasks_drawer_expanded = false;
        self.state.run.selected_task_id = None;
        self.state.view.status_panel_expanded = true;
        self.state.view.clear_status();
        self.choice_card.reset_selection();
        if self.try_restore_running_context(cx) {
            return;
        }
        self.state.run.active_plan = None;
        self.state.run.active_stage = None;
        self.state.run.queued_messages.clear();
        self.state.run.queue_paused_by_cancel = false;
        self.state.run.pending_interrupt_send = None;
        let store = self.ai_store.clone();
        let conversation_id = conv_id.to_owned();
        let display_conversation_id = conv_id.to_owned();
        self.tasks.conversation_load = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let tree = store.load_session_tree(&conversation_id);
                let view_state = store.load_conversation_view_state(&conversation_id);
                (tree, view_state)
            })
            .await;
            let (tree, view_state) = loaded.unwrap_or_else(|| {
                let failure = || transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_session_load".to_owned(),
                    reason: rust_i18n::t!("ai.background_task_failed").to_string(),
                };
                (Err(failure()), Err(failure()))
            });
            if this
                .update(cx, |this, cx| {
                    if this.state.conversation.load_seq != load_seq {
                        return;
                    }
                    match tree {
                        Ok(tree) => {
                            match view_state {
                                Ok(Some(persisted)) => {
                                    this.state
                                        .conversation
                                        .view_states
                                        .entry(display_conversation_id.clone())
                                        .or_insert(persisted);
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    log::warn!(
                                        "加载对话阅读状态失败（{}）：{err}",
                                        display_conversation_id
                                    );
                                }
                            }
                            let branch: Vec<_> =
                                tree.active_branch().into_iter().cloned().collect();
                            let items = this.state.load_entries(branch);
                            this.state.view.status_error = this
                                .state
                                .run
                                .background_run_errors
                                .remove(&display_conversation_id);
                            this.state
                                .restore_background_pause(&display_conversation_id);
                            this.restore_loaded_conversation(items, &display_conversation_id, cx);
                        }
                        Err(err) => {
                            this.message_stream.update(cx, |stream, cx| {
                                stream.clear_items(cx);
                            });
                            this.state
                                .run
                                .background_run_errors
                                .remove(&display_conversation_id);
                            this.state
                                .discard_background_pause(&display_conversation_id);
                            this.state.view.status_error = Some(
                                rust_i18n::t!(
                                    "ai.load_conversation_failed",
                                    error = err.to_string()
                                )
                                .to_string(),
                            );
                            this.sync_message_stream(true, false, cx);
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("AI 会话读取完成时视图已关闭，结果被丢弃");
            }
        }));
    }
}
