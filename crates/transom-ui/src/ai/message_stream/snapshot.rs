//! 消息流运行态快照的同步逻辑。

use gpui_kit::*;

use super::MessageStreamView;
use crate::app::ai::message_stream_types::MessageStreamSnapshot;

impl MessageStreamView {
    /// 同步父视图运行态元信息快照（零消息列表克隆）。
    pub(in crate::app::ai) fn sync_snapshot(
        &mut self,
        snap: MessageStreamSnapshot,
        reset_scroll_lock: bool,
        scroll_to_bottom: bool,
        cx: &mut Context<Self>,
    ) {
        self.is_running = snap.is_running;
        self.run_started_at = snap.run_started_at;
        self.active_stage = snap.active_stage;
        self.run_state = snap.run_state;
        self.status_banner = snap.status_banner;
        self.copied_key = snap.copied_key;
        self.has_active_terminal = snap.has_active_terminal;
        self.active_acp = snap.active_acp;
        self.managed_tasks = snap.managed_tasks;
        self.conversation_title = snap.conversation_title;
        if reset_scroll_lock {
            self.auto_scroll_locked = false;
            self.active_nav_dot = None;
            self.hovered_nav_dot = None;
            self.nav_overview_open = false;
            self.last_follow_scroll = None;
            self.pending_anchor = None;
            self.has_new_progress = false;
            self.scroll_to_bottom_request = None;
        }
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        if scroll_to_bottom && !self.auto_scroll_locked {
            self.has_new_progress = false;
            self.request_scroll_bottom();
        }
        cx.notify();
    }
}
