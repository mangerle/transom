//! AI 助手会话切换、分支历史分页加载与分支切换动作。

use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;
use gpui_kit::*;

/// 单次加载的历史条目页大小（从活动叶节点向根方向回溯）。
const HISTORY_PAGE_ENTRIES: usize = 60;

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
        self.state.reset_conversation_navigation();
        self.state.sync_run_attachment(conv_id);
        self.state.run.tasks_drawer_expanded = false;
        self.state.run.selected_task_id = None;
        self.state.view.status_panel_expanded = false;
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
        self.spawn_branch_load(conv_id.to_owned(), None, load_seq, cx);
    }

    /// 从存储按页加载指定分支的最近一页并恢复阅读状态。
    pub(super) fn spawn_branch_load(
        &mut self,
        conversation_id: String,
        leaf_entry_id: Option<String>,
        load_seq: u64,
        cx: &mut Context<Self>,
    ) {
        let store = self.ai_store.clone();
        let display_conversation_id = conversation_id.clone();
        self.tasks.conversation_load = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let page = store.load_session_branch_page(
                    &conversation_id,
                    leaf_entry_id.as_deref(),
                    0,
                    HISTORY_PAGE_ENTRIES,
                );
                let leaves = store.load_conversation_branch_leaves(&conversation_id);
                let view_state = store.load_conversation_view_state(&conversation_id);
                (page, leaves, view_state)
            })
            .await;
            let (page, leaves, view_state) = loaded.unwrap_or_else(|| {
                let failure = || transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_session_load".to_owned(),
                    reason: rust_i18n::t!("ai.background_task_failed").to_string(),
                };
                (Err(failure()), Err(failure()), Err(failure()))
            });
            if this
                .update(cx, |this, cx| {
                    if this.state.conversation.load_seq != load_seq {
                        return;
                    }
                    match page {
                        Ok(page) => {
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
                            let active_leaf = page.entries.last().map(|entry| entry.id.clone());
                            match leaves {
                                Ok(leaves) => this
                                    .state
                                    .apply_branch_leaves(leaves, active_leaf.as_deref()),
                                Err(err) => {
                                    log::warn!(
                                        "加载对话分支列表失败（{}）：{err}",
                                        display_conversation_id
                                    );
                                    this.state.conversation.branches.clear();
                                }
                            }
                            this.state.conversation.history_loaded_entries = page.entries.len();
                            this.state.conversation.history_has_more = page.has_more;
                            this.state.conversation.search_results.clear();
                            let items = this.state.load_entries(page.entries);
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

    /// 切换活动分支：保存当前滚动/折叠状态并在新分支加载后恢复。
    pub(super) fn reload_conversation_branch(
        &mut self,
        conversation_id: &str,
        leaf_entry_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.state.conversation.active_conversation_id.as_deref() != Some(conversation_id) {
            return;
        }
        let reading = self.message_stream.read(cx).reading_state();
        self.state
            .conversation
            .view_states
            .insert(conversation_id.to_owned(), reading);
        self.state.conversation.history_loaded_entries = 0;
        self.state.conversation.history_has_more = false;
        self.state.conversation.load_seq = self.state.conversation.load_seq.wrapping_add(1);
        let load_seq = self.state.conversation.load_seq;
        self.spawn_branch_load(
            conversation_id.to_owned(),
            Some(leaf_entry_id.to_owned()),
            load_seq,
            cx,
        );
    }

    /// 向更早历史分页，并把新页前置到消息流同时保持当前视口锚点。
    pub(super) fn load_earlier_history(&mut self, cx: &mut Context<Self>) {
        if !self.state.conversation.history_has_more {
            return;
        }
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        let offset = self.state.conversation.history_loaded_entries;
        let leaf_entry_id = self.state.conversation.active_leaf_id.clone();
        let reading = self.message_stream.read(cx).reading_state();
        let store = self.ai_store.clone();
        let target_conversation = conversation_id.clone();
        self.tasks.conversation_load = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                store.load_session_branch_page(
                    &conversation_id,
                    leaf_entry_id.as_deref(),
                    offset,
                    HISTORY_PAGE_ENTRIES,
                )
            })
            .await;
            let result = loaded.unwrap_or_else(|| {
                Err(transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_history_page".to_owned(),
                    reason: rust_i18n::t!("ai.background_task_failed").to_string(),
                })
            });
            if this
                .update(cx, |this, cx| {
                    if this.state.conversation.active_conversation_id.as_deref()
                        != Some(target_conversation.as_str())
                    {
                        return;
                    }
                    match result {
                        Ok(page) => {
                            if page.entries.is_empty() {
                                this.state.conversation.history_has_more = false;
                            } else {
                                this.state.conversation.history_loaded_entries = this
                                    .state
                                    .conversation
                                    .history_loaded_entries
                                    .saturating_add(page.entries.len());
                                this.state.conversation.history_has_more = page.has_more;
                                let older = this.state.convert_entries(page.entries);
                                this.message_stream.update(cx, |stream, cx| {
                                    stream.prepend_items_with_state(older, reading, cx);
                                });
                            }
                        }
                        Err(err) => {
                            this.state.view.status_error = Some(
                                rust_i18n::t!("ai.load_history_failed", error = err.to_string())
                                    .to_string(),
                            );
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("AI 历史分页加载完成时视图已关闭，结果被丢弃");
            }
        }));
    }

    /// 刷新会话索引并切换到刚分叉出的新对话。
    pub(super) fn refresh_conversations_and_select(
        &mut self,
        target_conversation_id: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.ai_store.clone();
        self.tasks.refresh_index = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || store.list_all_conversations()).await;
            if this
                .update(cx, |this, cx| {
                    match loaded {
                        Some(Ok(conversations)) => {
                            this.state.conversation.conversations = conversations;
                            this.select_conversation(&target_conversation_id, cx);
                        }
                        Some(Err(err)) => {
                            this.state.view.status_error = Some(
                                rust_i18n::t!("ai.load_local_data_failed", error = err.to_string())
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
                log::debug!("会话分叉后刷新索引时视图已关闭，结果被丢弃");
            }
        }));
    }

    /// 运行结束后轻量刷新当前对话的分支叶节点与活动分支标记。
    pub(super) fn refresh_conversation_branches(
        &mut self,
        conversation_id: String,
        cx: &mut Context<Self>,
    ) {
        let store = self.ai_store.clone();
        let target_conversation = conversation_id.clone();
        self.tasks.branches = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let active = store
                    .load_index()
                    .map_err(|err| err.to_string())?
                    .into_iter()
                    .find(|summary| summary.id == conversation_id)
                    .and_then(|summary| summary.active_leaf_id);
                let leaves = store
                    .load_conversation_branch_leaves(&conversation_id)
                    .map_err(|err| err.to_string())?;
                Ok::<_, String>((active, leaves))
            })
            .await;
            let Some(Ok((active, leaves))) = loaded else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.state.conversation.active_conversation_id.as_deref()
                    != Some(target_conversation.as_str())
                {
                    return;
                }
                this.state.apply_branch_leaves(leaves, active.as_deref());
                cx.notify();
            });
        }));
    }
}
