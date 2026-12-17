//! 流式末尾视图与消息模型之间的同步逻辑。

use gpui_kit::*;

use super::MessageStreamView;
use crate::app::ai::streaming_tail::build_tail_callbacks;
use crate::app::ai::work_group::DisplayBlock;
use transom_core::AiRunState;

impl MessageStreamView {
    /// 将当前末尾独立流式条目同步到 [`StreamingTailView`](crate::app::ai::streaming_tail::StreamingTailView) 子实体；无独立流式条目时清空。
    pub(super) fn sync_streaming_tail(&mut self, cx: &mut Context<Self>) {
        let Some(tail_block) = self.streaming_tail_block_info() else {
            self.streaming_tail.update(cx, |tail, cx| tail.clear(cx));
            self.sync_pending_reply(cx);
            return;
        };
        let (item_idx, after_work_group) = tail_block;
        let item = self.model.items()[item_idx].clone();
        let copied_key = self.copied_key.clone();
        let has_active_terminal = self.has_active_terminal;
        let has_active_work_group = self.block_cache.as_ref().is_some_and(|cache| {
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
        let code = self.cached_code_callbacks(cx);
        let callbacks = build_tail_callbacks(cx.entity(), code);
        self.streaming_tail.update(cx, |tail, cx| {
            let lifecycle_busy = matches!(
                self.run_state,
                Some(AiRunState::Cancelling | AiRunState::AwaitingSettlement)
            );
            tail.set_show_streaming_hint(
                !has_active_work_group && self.active_stage.is_none() && !lifecycle_busy,
                cx,
            );
            tail.sync(
                Some(item),
                after_work_group,
                copied_key,
                has_active_terminal,
                callbacks,
                cx,
            );
        });
        self.sync_pending_reply(cx);
    }
}
