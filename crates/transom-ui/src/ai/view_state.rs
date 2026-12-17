//! 对话阅读状态的暂存、原位恢复与 SQLite 防抖持久化。

use std::time::Duration;

use gpui_kit::*;

use super::state::{ConversationViewState, UiChatItem};
use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;

/// 阅读状态写入 SQLite 的防抖间隔：滚动/展开高频触发只写最后一帧快照。
const VIEW_STATE_SAVE_DEBOUNCE: Duration = Duration::from_millis(350);

impl AiAssistantView {
    /// 暂存当前对话的阅读位置与展开卡片集合，并排队持久化。
    pub(super) fn save_conversation_view_state(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        let state = self.message_stream.read(cx).reading_state();
        self.state
            .conversation
            .view_states
            .insert(conversation_id.clone(), state.clone());
        self.queue_view_state_save(conversation_id, state, cx);
    }

    /// 阅读状态或展开状态变化后采集最新快照并排队防抖落盘。
    pub(super) fn schedule_view_state_persist(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        let state = self.message_stream.read(cx).reading_state();
        self.state
            .conversation
            .view_states
            .insert(conversation_id.clone(), state.clone());
        self.queue_view_state_save(conversation_id, state, cx);
    }

    /// 写入最新待保存快照；后台任务运行期间仅覆盖槽位，不重复派生任务。
    fn queue_view_state_save(
        &mut self,
        conversation_id: String,
        state: ConversationViewState,
        cx: &mut Context<Self>,
    ) {
        self.pending_view_state = Some((conversation_id, state));
        if self.view_state_save_running {
            return;
        }
        self.view_state_save_running = true;
        let store = self.ai_store.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(VIEW_STATE_SAVE_DEBOUNCE)
                    .await;
                let job = match this.update(cx, |this, _| this.pending_view_state.take()) {
                    Ok(job) => job,
                    Err(_) => break,
                };
                let Some((conversation_id, state)) = job else {
                    let _ = this.update(cx, |this, _| {
                        this.view_state_save_running = false;
                    });
                    break;
                };
                let store_clone = store.clone();
                let result = spawn_blocking_local(move || {
                    store_clone.save_conversation_view_state(&conversation_id, &state)
                })
                .await;
                let alive = this
                    .update(cx, |this, cx| {
                        let failure = match result {
                            Some(Ok(())) => None,
                            Some(Err(err)) => Some(err.to_string()),
                            None => Some(rust_i18n::t!("ai.background_task_failed").to_string()),
                        };
                        if let Some(error) = failure {
                            this.state.view.status_error = Some(
                                rust_i18n::t!("ai.view_state_save_failed", error = error)
                                    .to_string(),
                            );
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        self.tasks.view_state_save = Some(task);
    }

    /// 取出并移除指定对话的阅读状态快照；不存在时返回默认状态。
    fn take_conversation_view_state(&mut self, conversation_id: &str) -> ConversationViewState {
        self.state
            .conversation
            .view_states
            .remove(conversation_id)
            .unwrap_or_default()
    }

    /// 用历史条目替换消息流并恢复该对话的展开状态与阅读位置。
    pub(super) fn restore_loaded_conversation(
        &mut self,
        items: Vec<UiChatItem>,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) {
        let state = self.take_conversation_view_state(conversation_id);
        self.message_stream.update(cx, |stream, cx| {
            stream.replace_items_with_state(items, state, cx);
        });
        self.sync_message_stream(false, false, cx);
    }

    /// 恢复后台仍在运行的对话时，恢复其阅读位置；无快照时回落到默认跟随底部。
    pub(super) fn restore_running_conversation_view(&mut self, cx: &mut Context<Self>) {
        let state = self
            .state
            .conversation
            .active_conversation_id
            .as_deref()
            .and_then(|id| self.state.conversation.view_states.remove(id));
        if let Some(state) = state {
            self.message_stream.update(cx, |stream, cx| {
                stream.restore_reading_state(state, cx);
            });
            self.sync_message_stream(false, false, cx);
        } else {
            self.sync_message_stream(true, true, cx);
        }
    }
}
