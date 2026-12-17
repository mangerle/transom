//! 消息流与等待回复占位子视图之间的同步逻辑。

use std::rc::Rc;

use gpui_kit::*;

use super::MessageStreamView;
use crate::app::ai::message_stream_types::MessageStreamEvent;
use crate::app::ai::pending_reply::{PendingReplySync, StopCallback};
use crate::app::ai::work_group::DisplayBlock;
use transom_core::AiRunState;

impl MessageStreamView {
    /// 根据当前运行态、流式尾部与工作组状态同步等待回复占位行。
    pub(super) fn sync_pending_reply(&mut self, cx: &mut Context<Self>) {
        let active_work_group = self.block_cache.as_ref().is_some_and(|cache| {
            cache.blocks.iter().any(|block| {
                matches!(
                    block,
                    DisplayBlock::WorkGroup {
                        in_progress: true,
                        ..
                    }
                )
            })
        });
        let lifecycle_busy = matches!(
            self.run_state,
            Some(AiRunState::Cancelling | AiRunState::AwaitingSettlement)
        );
        let active = self.is_running
            && !self.model.is_empty()
            && (lifecycle_busy
                || (!active_work_group && self.streaming_tail_block_info().is_none()));
        let can_stop = active && !lifecycle_busy;
        let on_stop: Option<StopCallback> = can_stop.then(|| {
            let view = cx.entity();
            let callback: StopCallback = Rc::new(move |_window: &mut Window, cx: &mut App| {
                view.update(cx, |_, cx| cx.emit(MessageStreamEvent::StopCurrentRun));
            });
            callback
        });
        let stage = self.active_stage.clone();
        let run_state = self.run_state;
        let started_at = self.run_started_at;
        self.pending_reply.update(cx, |pending, cx| {
            pending.sync(
                PendingReplySync {
                    active,
                    stage,
                    run_state,
                    started_at,
                    on_stop,
                },
                cx,
            );
        });
    }
}
