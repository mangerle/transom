//! 消息级重新生成、会话分叉、分支切换与会话内搜索交互动作。

use gpui_kit::*;
use transom_core::{AiCommand, AppCommand};

use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;

impl AiAssistantView {
    /// 从指定助手回复重新生成回答：截断本地旧分支视图并复用原用户消息新建分支。
    pub(in crate::app::ai) fn regenerate_message(
        &mut self,
        assistant_entry_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_run_is_current() {
            self.state.view.status_error = Some(rust_i18n::t!("ai.regenerate_busy").to_string());
            cx.notify();
            return;
        }
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.no_active_conversation").to_string());
            cx.notify();
            return;
        };
        let Some(user_entry_id) = self
            .message_stream
            .read(cx)
            .find_user_before_assistant(assistant_entry_id)
        else {
            return;
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let req = self.build_prompt_request(
            run_id.clone(),
            String::new(),
            Vec::new(),
            None,
            Some(assistant_entry_id.to_owned()),
        );
        if let Err(err) = self
            .command_tx
            .try_send(AppCommand::Ai(Box::new(AiCommand::SendPrompt(Box::new(
                req,
            )))))
        {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.send_failed", error = err.to_string()).to_string());
            cx.notify();
            return;
        }
        self.message_stream.update(cx, |stream, cx| {
            stream.truncate_after_entry(&user_entry_id, cx);
            stream.reset_and_scroll_bottom(cx);
        });
        self.state.view.clear_status();
        self.state.run.active_stage = Some(transom_core::AiRunStage::PreparingContext);
        self.state.begin_run(run_id, Some(conversation_id));
        self.sync_message_stream(false, true, cx);
        cx.notify();
    }

    /// 从指定消息条目分叉出新对话，成功事件到达后切换至新会话。
    pub(in crate::app::ai) fn fork_conversation(&mut self, entry_id: &str, cx: &mut Context<Self>) {
        if self.state.active_run_is_current() {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.conversation_busy_action").to_string());
            cx.notify();
            return;
        }
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        self.send_ai_command(
            AiCommand::ForkConversation {
                conversation_id,
                entry_id: entry_id.to_owned(),
            },
            cx,
        );
        cx.notify();
    }

    /// 请求切换当前对话的活动分支叶节点。
    pub(in crate::app::ai) fn switch_conversation_branch(
        &mut self,
        leaf_entry_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_run_is_current() {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.conversation_busy_action").to_string());
            cx.notify();
            return;
        }
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        if self.state.conversation.active_leaf_id.as_deref() == Some(leaf_entry_id) {
            return;
        }
        self.send_ai_command(
            AiCommand::SwitchConversationBranch {
                conversation_id,
                leaf_entry_id: leaf_entry_id.to_owned(),
            },
            cx,
        );
        cx.notify();
    }

    /// 展开或收起会话内搜索面板。
    pub(in crate::app::ai) fn toggle_chat_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.conversation.search_open = !self.state.conversation.search_open;
        if self.state.conversation.search_open {
            self.chat_search_input
                .update(cx, |input, cx| input.focus_handle(cx).focus(window, cx));
        } else {
            self.state.conversation.search_results.clear();
        }
        cx.notify();
    }

    /// 切换搜索范围（仅回答 / 包含工具输出），已有查询时立即重新搜索。
    pub(in crate::app::ai) fn toggle_search_include_tools(&mut self, cx: &mut Context<Self>) {
        self.state.conversation.search_include_tools =
            !self.state.conversation.search_include_tools;
        let query = self.chat_search_input.read(cx).value().to_string();
        if !query.trim().is_empty() {
            self.run_conversation_search(cx);
        } else {
            cx.notify();
        }
    }

    /// 在当前分支执行会话内搜索。
    pub(in crate::app::ai) fn run_conversation_search(&mut self, cx: &mut Context<Self>) {
        let query = self.chat_search_input.read(cx).value().trim().to_owned();
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        if query.is_empty() {
            self.state.conversation.search_results.clear();
            cx.notify();
            return;
        }
        let include_tools = self.state.conversation.search_include_tools;
        let store = self.ai_store.clone();
        let target_conversation = conversation_id.clone();
        let expected_query = query.clone();
        self.tasks.search = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let tree = store.load_session_tree(&conversation_id)?;
                Ok::<_, transom_ai_contracts::AiError>(
                    tree.search_active_branch(&query, include_tools),
                )
            })
            .await;
            let result = loaded.unwrap_or_else(|| {
                Err(transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_conversation_search".to_owned(),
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
                    let current_query = this.chat_search_input.read(cx).value().trim().to_owned();
                    if current_query != expected_query {
                        return;
                    }
                    match result {
                        Ok(results) => {
                            this.state.conversation.search_results = results;
                        }
                        Err(err) => {
                            this.state.conversation.search_results.clear();
                            this.state.view.status_error = Some(
                                rust_i18n::t!("ai.chat_search_failed", error = err.to_string())
                                    .to_string(),
                            );
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("会话搜索完成时视图已关闭，结果被丢弃");
            }
        }));
        cx.notify();
    }

    /// 跳转到搜索结果对应的消息条目并展开所在工作组；若命中更早分页则先加载到该条。
    pub(in crate::app::ai) fn jump_to_search_hit(
        &mut self,
        entry_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.message_stream.read(cx).contains_item_id(entry_id) {
            self.message_stream.update(cx, |stream, cx| {
                stream.scroll_to_item_id(entry_id, cx);
            });
            cx.notify();
            return;
        }
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        let offset = self.state.conversation.history_loaded_entries;
        let leaf_entry_id = self.state.conversation.active_leaf_id.clone();
        let reading = self.message_stream.read(cx).reading_state();
        let store = self.ai_store.clone();
        let target_entry = entry_id.to_owned();
        let target_in_task = target_entry.clone();
        let target_conversation = conversation_id.clone();
        let store_task = store.clone();
        self.tasks.search = Some(cx.spawn(async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let mut offset = offset;
                let mut pages: Vec<Vec<transom_ai_contracts::SessionEntry>> = Vec::new();
                let mut has_more = true;
                let mut found = false;
                while has_more && !found {
                    let page = store_task.load_session_branch_page(
                        &conversation_id,
                        leaf_entry_id.as_deref(),
                        offset,
                        60,
                    )?;
                    if page.entries.is_empty() {
                        break;
                    }
                    offset = offset.saturating_add(page.entries.len());
                    found = page.entries.iter().any(|entry| entry.id == target_in_task);
                    pages.push(page.entries);
                    has_more = page.has_more;
                }
                Ok::<_, transom_ai_contracts::AiError>((pages, offset, has_more))
            })
            .await;
            let result = loaded.unwrap_or_else(|| {
                Err(transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_search_jump".to_owned(),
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
                        Ok((pages, offset, has_more)) => {
                            let mut entries = Vec::new();
                            for page in pages.into_iter().rev() {
                                entries.extend(page);
                            }
                            this.state.conversation.history_loaded_entries = offset;
                            this.state.conversation.history_has_more = has_more;
                            if !entries.is_empty() {
                                let older = this.state.convert_entries(entries);
                                this.message_stream.update(cx, |stream, cx| {
                                    stream.prepend_items_with_state(older, reading, cx);
                                });
                            }
                            let id = target_entry.clone();
                            this.message_stream.update(cx, |stream, cx| {
                                stream.scroll_to_item_id(&id, cx);
                            });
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
                log::debug!("搜索跳转补载历史时视图已关闭，结果被丢弃");
            }
        }));
        cx.notify();
    }

    /// 供输入框订阅回调调用：读取当前输入框并触发搜索。
    pub(in crate::app::ai) fn submit_chat_search(&mut self, cx: &mut Context<Self>) {
        self.run_conversation_search(cx);
    }
}
