//! 消息流阅读状态快照：滚动位置、自动跟随锁定与卡片展开集合。

use gpui_kit::*;

use super::MessageStreamView;
use super::virtual_scroll::{LayoutSnapshot, ScrollAnchor, bottom_scroll_target};
use crate::app::ai::state::{ConversationViewState, UiChatItem};

impl MessageStreamView {
    /// 导出当前阅读状态，供会话切换暂存与 SQLite 防抖持久化。
    pub(in crate::app::ai) fn reading_state(&self) -> ConversationViewState {
        let (viewport_top, anchor) = if self.scroll_to_bottom_request.is_some() {
            let heights = self.height_cache.borrow();
            let blocks = self
                .block_cache
                .as_ref()
                .map(|cache| cache.blocks.as_slice())
                .unwrap_or(&[]);
            let handle_height = self.scroll_handle.bounds().size.height;
            let viewport_height = if f32::from(handle_height) > 0.0 {
                handle_height
            } else {
                self.last_layout
                    .as_ref()
                    .map(LayoutSnapshot::viewport_height)
                    .unwrap_or(handle_height)
            };
            match bottom_scroll_target(
                blocks,
                self.model.items(),
                &heights,
                self.model.expanded_cards(),
                viewport_height,
            ) {
                Some((anchor, bottom_top)) => (bottom_top, Some(anchor)),
                None => (px(0.0), None),
            }
        } else {
            let viewport_top = px((-f32::from(self.scroll_handle.offset().y)).max(0.0));
            let anchor = self
                .last_layout
                .as_ref()
                .and_then(|layout| layout.anchor_at(viewport_top));
            (viewport_top, anchor)
        };
        ConversationViewState {
            expanded_cards: self.model.expanded_cards().clone(),
            scroll_offset_y: f32::from(viewport_top),
            auto_scroll_locked: self.auto_scroll_locked,
            anchor_block_id: anchor.as_ref().map(|anchor| anchor.block_id.clone()),
            anchor_offset_y: anchor
                .as_ref()
                .map(|anchor| f32::from(anchor.offset_y))
                .unwrap_or(0.0),
        }
    }

    /// 用历史条目替换消息流并恢复对应会话的展开状态与阅读位置。
    pub(in crate::app::ai) fn replace_items_with_state(
        &mut self,
        items: Vec<UiChatItem>,
        state: ConversationViewState,
        cx: &mut Context<Self>,
    ) {
        self.model
            .replace_items_with_expanded(items, state.expanded_cards.clone());
        self.reset_virtual_state();
        self.apply_reading_state(state);
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 在消息流头部合并更早一页消息，并用传入阅读状态保持当前视口锚点。
    pub(in crate::app::ai) fn prepend_items_with_state(
        &mut self,
        older: Vec<UiChatItem>,
        state: ConversationViewState,
        cx: &mut Context<Self>,
    ) {
        self.model.prepend_items(older);
        self.reset_virtual_state();
        self.apply_reading_state(state);
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 仅恢复阅读位置与自动跟随锁定，不重建消息模型。
    pub(in crate::app::ai) fn restore_reading_state(
        &mut self,
        state: ConversationViewState,
        cx: &mut Context<Self>,
    ) {
        self.apply_reading_state(state);
        cx.notify();
    }

    /// 应用阅读状态：优先使用稳定块锚点，缺少锚点时回退到像素偏移。
    fn apply_reading_state(&mut self, state: ConversationViewState) {
        self.auto_scroll_locked = state.auto_scroll_locked;
        self.scroll_to_bottom_request = None;
        self.active_nav_dot = None;
        self.last_follow_scroll = None;
        self.has_new_progress = false;
        let fallback_offset = if state.scroll_offset_y.is_finite() {
            state.scroll_offset_y.max(0.0)
        } else {
            0.0
        };
        // 无论锚点是否存在都先恢复像素偏移：分支切换后若锚点块不在新分支，
        // 虚拟布局回退时仍能停留在相近阅读位置而不是跳回顶部。
        self.scroll_handle
            .set_offset(point(px(0.0), px(-fallback_offset)));
        if let Some(anchor) = ScrollAnchor::from_state(state.anchor_block_id, state.anchor_offset_y)
        {
            self.pending_anchor = Some(anchor);
        } else {
            self.pending_anchor = None;
        }
    }
}
