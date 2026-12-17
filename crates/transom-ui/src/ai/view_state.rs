//! 对话切换时的阅读状态暂存与原位恢复。

use gpui_kit::*;

use super::state::{ConversationViewState, UiChatItem};
use super::view::AiAssistantView;

impl AiAssistantView {
    /// 暂存当前对话的阅读位置与展开卡片集合。
    pub(super) fn save_conversation_view_state(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        let state = self.message_stream.read(cx).reading_state();
        self.state
            .conversation
            .view_states
            .insert(conversation_id, state);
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
