//! 消息流滚动事件、虚拟窗口解析与滚动锚点交互。

use std::time::Duration;

use gpui_kit::base::Transition;
use gpui_kit::*;

use super::MessageStreamView;
use super::virtual_scroll::{
    ScrollAnchor, VirtualLayoutParams, VirtualWindow, block_key, compute_virtual_window,
    snapshot_from_window, viewport_top_for_anchor,
};
use crate::app::ai::message_stream_types::MessageStreamEvent;
use crate::app::ai::work_group::{DisplayBlock, chat_item_id};

impl MessageStreamView {
    /// 请求虚拟窗口与 GPUI 滚动句柄同步贴底，并分配递增序号防止旧帧误清更新请求。
    pub(super) fn request_scroll_bottom(&mut self) {
        self.next_scroll_bottom_id = self.next_scroll_bottom_id.wrapping_add(1);
        self.scroll_to_bottom_request = Some(self.next_scroll_bottom_id);
        self.scroll_handle.scroll_to_bottom();
    }

    /// 消费已完成预绘制的显式贴底请求；若期间已发起新请求则保留最新请求。
    pub(super) fn complete_scroll_bottom_request(&mut self, request_id: u64) {
        if self.scroll_to_bottom_request == Some(request_id) {
            self.scroll_to_bottom_request = None;
        }
    }

    /// 当前是否应让虚拟窗口持续贴底。
    ///
    /// GPUI 的 `scroll_to_bottom` 延迟到预绘制阶段生效，而虚拟窗口更早就要决定
    /// 渲染哪些块；因此显式回底请求必须与运行中自动跟随一起参与判断。
    pub(super) fn follows_bottom(&self) -> bool {
        self.scroll_to_bottom_request.is_some() || (self.is_running && !self.auto_scroll_locked)
    }

    /// 按当前高度缓存、滚动偏移或待恢复锚点解析本次虚拟渲染窗口。
    pub(super) fn resolve_virtual_window(&mut self, viewport_height: Pixels) -> VirtualWindow {
        self.refresh_block_cache();
        let auto_following = self.follows_bottom();
        let mut anchor_missing = false;
        let (anchor_top, window) = {
            let heights = self.height_cache.borrow();
            let items = self.model.items();
            let expanded_cards = self.model.expanded_cards();
            let blocks = self
                .block_cache
                .as_ref()
                .map(|cache| cache.blocks.as_slice())
                .unwrap_or(&[]);
            let anchor_top = if auto_following {
                None
            } else {
                match self.pending_anchor.as_ref() {
                    Some(anchor) => {
                        match viewport_top_for_anchor(
                            blocks,
                            items,
                            &heights,
                            expanded_cards,
                            anchor,
                        ) {
                            Some(top) => Some(top),
                            None => {
                                anchor_missing = true;
                                None
                            }
                        }
                    }
                    None => None,
                }
            };
            let requested_viewport_top = if anchor_top.is_some() {
                anchor_top
            } else if auto_following {
                None
            } else {
                Some(px((-f32::from(self.scroll_handle.offset().y)).max(0.0)))
            };
            let window = compute_virtual_window(VirtualLayoutParams {
                blocks,
                items,
                heights: &heights,
                expanded_cards,
                viewport_height,
                requested_viewport_top,
                auto_follow: auto_following,
            });
            (anchor_top, window)
        };
        if anchor_missing {
            self.pending_anchor = None;
        }
        if !auto_following
            && anchor_top.is_some()
            && (-f32::from(self.scroll_handle.offset().y) - f32::from(window.viewport_top)).abs()
                > 0.5
        {
            self.scroll_handle
                .set_offset(point(px(0.0), -window.viewport_top));
        }
        if auto_following {
            self.scroll_handle.scroll_to_bottom();
        }
        self.last_layout = Some(snapshot_from_window(&window));
        window
    }

    /// 处理用户滚动事件：切换自动跟随锁、清除待恢复锚点并触发阅读状态持久化。
    pub(super) fn handle_scroll_event(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let dy = event.delta.pixel_delta(px(16.0)).y;
        if dy > px(0.5) {
            self.scroll_to_bottom_request = None;
            self.auto_scroll_locked = true;
            self.active_nav_dot = None;
            self.pending_anchor = None;
        } else if dy < px(-0.5) {
            self.scroll_to_bottom_request = None;
            let max_y = self.scroll_handle.max_offset().y;
            let off_y = -self.scroll_handle.offset().y;
            if max_y - off_y <= px(24.0) {
                self.auto_scroll_locked = false;
                self.has_new_progress = false;
            }
            self.active_nav_dot = None;
            self.pending_anchor = None;
        }
        cx.emit(MessageStreamEvent::ViewStateChanged);
        cx.notify();
    }

    /// 用户向上阅读期间记录底部有新进展，用于显示明确的「新进展」提示。
    pub(super) fn note_new_progress(&mut self) -> bool {
        if self.is_running && self.auto_scroll_locked && !self.has_new_progress {
            self.has_new_progress = true;
            true
        } else {
            false
        }
    }

    /// 显式解锁并贴到底部（例如发送新提问或点击新进展按钮），同时同步虚拟窗口目标。
    pub(in crate::app::ai) fn reset_and_scroll_bottom(&mut self, cx: &mut Context<Self>) {
        self.auto_scroll_locked = false;
        self.active_nav_dot = None;
        self.has_new_progress = false;
        self.pending_anchor = None;
        self.request_scroll_bottom();
        cx.emit(MessageStreamEvent::ViewStateChanged);
        cx.notify();
    }

    /// 跳转到指定导航点对应的消息块并锁定自动滚底。
    pub(in crate::app::ai) fn jump_to_nav_dot(
        &mut self,
        dot_idx: usize,
        block_idx: usize,
        cx: &mut Context<Self>,
    ) {
        self.refresh_block_cache();
        let key = self
            .block_cache
            .as_ref()
            .and_then(|cache| cache.blocks.get(block_idx))
            .map(|block| block_key(block, self.model.items()).to_owned());
        if let Some(block_id) = key {
            self.pending_anchor = Some(ScrollAnchor {
                block_id,
                offset_y: px(0.0),
            });
        }
        self.auto_scroll_locked = true;
        self.scroll_to_bottom_request = None;
        self.active_nav_dot = Some(dot_idx);
        cx.emit(MessageStreamEvent::ViewStateChanged);
        cx.notify();
    }

    /// 记录输出分页变化并刷新消息流及流式 Markdown 块子视图。
    pub(in crate::app::ai) fn set_output_page(
        &mut self,
        key: String,
        page: usize,
        cx: &mut Context<Self>,
    ) {
        self.output_pages.set_page(&key, page);
        if self.streaming_tail_block_info().is_some() {
            self.streaming_tail
                .update(cx, |tail, cx| tail.refresh_markdown_blocks(cx));
        }
        cx.notify();
    }

    /// 采样指定工作组的展开进度（0 折叠到 1 展开），状态独立于屏幕挂载保持稳定。
    pub(super) fn sample_workgroup_reveal(
        &self,
        id: &str,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> f32 {
        let state = {
            let mut map = self.workgroup_reveals.borrow_mut();
            map.entry(id.to_owned()).or_default().clone()
        };
        let target = if expanded { 1.0 } else { 0.0 };
        state
            .sample(
                target,
                Transition::new(Duration::from_millis(180)),
                window,
                cx,
            )
            .value
    }

    /// 滚动到指定消息条目所在展示块，并在命中折叠工作组时自动展开。
    pub(in crate::app::ai) fn scroll_to_item_id(&mut self, item_id: &str, cx: &mut Context<Self>) {
        self.refresh_block_cache();
        let target_index = self
            .model
            .items()
            .iter()
            .position(|item| chat_item_id(item) == item_id);
        let Some(target_index) = target_index else {
            return;
        };
        let block_index = self.block_cache.as_ref().and_then(|cache| {
            cache.blocks.iter().position(|block| match block {
                DisplayBlock::Single(index) => *index == target_index,
                DisplayBlock::WorkGroup { start, end, .. } => {
                    *start <= target_index && target_index < *end
                }
            })
        });
        let Some(block_index) = block_index else {
            return;
        };
        if let Some(DisplayBlock::WorkGroup { id, .. }) = self
            .block_cache
            .as_ref()
            .and_then(|cache| cache.blocks.get(block_index))
        {
            let group_id = id.clone();
            self.model.ensure_expanded(&group_id);
            self.refresh_block_cache();
        }
        let key = self
            .block_cache
            .as_ref()
            .and_then(|cache| cache.blocks.get(block_index))
            .map(|block| block_key(block, self.model.items()).to_owned());
        let Some(key) = key else {
            return;
        };
        self.pending_anchor = Some(ScrollAnchor {
            block_id: key,
            offset_y: px(0.0),
        });
        self.auto_scroll_locked = true;
        self.scroll_to_bottom_request = None;
        self.has_new_progress = false;
        self.active_nav_dot = None;
        cx.emit(MessageStreamEvent::ViewStateChanged);
        cx.notify();
    }

    /// 将布局缓存与测量缓存回到初始状态（清空/切换模型时调用）。
    pub(super) fn reset_virtual_state(&mut self) {
        self.height_cache.borrow_mut().clear();
        self.tool_outputs.clear();
        self.output_pages.clear();
        self.workgroup_reveals.borrow_mut().clear();
        self.pending_anchor = None;
        self.last_layout = None;
        self.has_new_progress = false;
        self.scroll_to_bottom_request = None;
    }
}

#[cfg(test)]
#[path = "scrolling_tests.rs"]
mod tests;
