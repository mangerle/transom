//! 独立的 AI 消息流 GPUI 实体：承载消息列表渲染、流式局部增量更新、滚动跟踪与导航点。
//!
//! 设计原理（Why）：
//! - 高频流式 `TextDelta` / `ReasoningDelta` 重绘隔离在本实体内，顶栏、抽屉与输入区不陪跑重绘；
//! - 单向数据流：父视图经 `sync_snapshot` / `apply_streaming_delta` 向下推送数据，
//!   交互经 [`MessageStreamEvent`] 向上冒泡，渲染链路严禁 `read_entity` 反向读取。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::TransitionState;
use gpui_kit::*;
use transom_core::{AiAppEvent, AiRunStage, AiRunState};

use super::markdown_blocks::CodeBlockCallbacks;
use super::message_stream_render::build_code_callbacks;
use super::message_stream_types::{AiStatusBanner, MessageStreamEvent};
use super::output_pages::OutputPages;
use super::pending_reply::PendingReplyView;
use super::state::{MessageStreamModel, UiChatItem, UserMessageDelivery};
use super::streaming_tail::StreamingTailView;
use super::task_bar::UiManagedTask;
use super::work_group::{DisplayBlock, MessageBlockCache, group_chat_items};
use crate::app::ai::tool_output_scroll::ToolOutputSessions;
mod pending;
mod reading;
mod render;
mod scrolling;
mod snapshot;
mod tail;
mod virtual_scroll;
use virtual_scroll::{HeightCache, LayoutSnapshot, ScrollAnchor, new_height_cache};

/// 独立的 AI 消息流视图实体（消息流单一数据源的唯一持有者）。
pub(in crate::app::ai) struct MessageStreamView {
    model: MessageStreamModel,
    is_running: bool,
    run_started_at: Option<Instant>,
    active_stage: Option<AiRunStage>,
    run_state: Option<AiRunState>,
    status_banner: Option<AiStatusBanner>,
    copied_key: Option<String>,
    has_active_terminal: bool,
    active_acp: Option<(String, String)>,
    managed_tasks: Vec<UiManagedTask>,
    block_cache: Option<MessageBlockCache>,
    code_callbacks: Option<CodeBlockCallbacks>,
    streaming_tail: Entity<StreamingTailView>,
    pending_reply: Entity<PendingReplyView>,
    last_follow_scroll: Option<Instant>,
    height_cache: HeightCache,
    tool_outputs: ToolOutputSessions,
    output_pages: OutputPages,
    workgroup_reveals: Rc<RefCell<HashMap<String, TransitionState<f32>>>>,
    pending_anchor: Option<ScrollAnchor>,
    last_layout: Option<LayoutSnapshot>,
    has_new_progress: bool,
    /// 显式请求贴底的序号，确保虚拟窗口先于 GPUI 的延迟滚动切换到末尾块，
    /// 并在预绘制稳定后按序号消费，避免空闲态持续粘底或旧帧误清更新请求。
    scroll_to_bottom_request: Option<u64>,
    next_scroll_bottom_id: u64,
    pub(in crate::app::ai) scroll_handle: ScrollHandle,
    pub(in crate::app::ai) auto_scroll_locked: bool,
    pub(in crate::app::ai) active_nav_dot: Option<usize>,
    pub(in crate::app::ai) hovered_nav_dot: Option<usize>,
    pub(in crate::app::ai) nav_overview_open: bool,
    pub(in crate::app::ai) conversation_title: Option<String>,
}

impl EventEmitter<MessageStreamEvent> for MessageStreamView {}

impl MessageStreamView {
    pub(in crate::app::ai) fn new(cx: &mut Context<Self>) -> Self {
        let streaming_tail = cx.new(StreamingTailView::new);
        let pending_reply = cx.new(|_| PendingReplyView::new());
        Self {
            model: MessageStreamModel::default(),
            is_running: false,
            run_started_at: None,
            active_stage: None,
            run_state: None,
            status_banner: None,
            copied_key: None,
            has_active_terminal: false,
            active_acp: None,
            managed_tasks: Vec::new(),
            block_cache: None,
            code_callbacks: None,
            streaming_tail,
            pending_reply,
            last_follow_scroll: None,
            height_cache: new_height_cache(),
            tool_outputs: ToolOutputSessions::default(),
            output_pages: OutputPages::default(),
            workgroup_reveals: Rc::new(RefCell::new(HashMap::new())),
            pending_anchor: None,
            last_layout: None,
            has_new_progress: false,
            scroll_to_bottom_request: None,
            next_scroll_bottom_id: 0,
            scroll_handle: ScrollHandle::new(),
            auto_scroll_locked: false,
            active_nav_dot: None,
            hovered_nav_dot: None,
            nav_overview_open: false,
            conversation_title: None,
        }
    }

    /// 返回当前消息条目总数。
    pub(in crate::app::ai) fn item_count(&self) -> usize {
        self.model.item_count()
    }

    /// 返回最后一条已完成助手回复的 `(id, text)`。
    pub(in crate::app::ai) fn last_completed_assistant(&self) -> Option<(&str, &str)> {
        self.model.last_completed_assistant()
    }

    /// 返回最后一条助手消息的 ID。
    pub(in crate::app::ai) fn last_assistant_id(&self) -> Option<&str> {
        self.model.last_assistant_id()
    }

    /// 原地消费控制平面事件并更新唯一消息流数据源。
    pub(in crate::app::ai) fn apply_app_event(
        &mut self,
        event: &AiAppEvent,
        active_model_name: Option<String>,
        is_current_conversation: bool,
        cx: &mut Context<Self>,
    ) {
        self.model
            .apply_app_event(event, active_model_name, is_current_conversation);
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        self.note_new_progress();
        cx.notify();
    }

    /// 取出当前消息流数据模型并置为空（切换离开运行中对话时保存后台流状态）。
    pub(in crate::app::ai) fn take_model(&mut self, cx: &mut Context<Self>) -> MessageStreamModel {
        let model = std::mem::take(&mut self.model);
        self.reset_virtual_state();
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
        model
    }

    /// 恢复已保存的消息流数据模型（切回后台运行中对话时无缝续播）。
    pub(in crate::app::ai) fn restore_model(
        &mut self,
        model: MessageStreamModel,
        cx: &mut Context<Self>,
    ) {
        self.model = model;
        self.reset_virtual_state();
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 清空全部消息流。
    pub(in crate::app::ai) fn clear_items(&mut self, cx: &mut Context<Self>) {
        self.model.clear();
        self.reset_virtual_state();
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 追加单条消息条目。
    pub(in crate::app::ai) fn push_item(&mut self, item: UiChatItem, cx: &mut Context<Self>) {
        self.model.push_item(item);
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 判断指定条目 ID 是否已在当前消息流模型中。
    pub(in crate::app::ai) fn contains_item_id(&self, item_id: &str) -> bool {
        self.model
            .items()
            .iter()
            .any(|item| super::work_group::chat_item_id(item) == item_id)
    }

    /// 查找指定助手回复之前最近的用户消息条目 ID（用于重新生成）。
    pub(in crate::app::ai) fn find_user_before_assistant(
        &self,
        assistant_entry_id: &str,
    ) -> Option<String> {
        self.model.find_user_before_assistant(assistant_entry_id)
    }

    /// 截断指定用户消息之后的本地消息项并刷新视图。
    pub(in crate::app::ai) fn truncate_after_entry(
        &mut self,
        user_entry_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.model.truncate_after_item_id(user_entry_id) {
            return;
        }
        self.reset_virtual_state();
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 按消息 ID 删除条目。
    pub(in crate::app::ai) fn remove_item_by_id(
        &mut self,
        target_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.model.remove_item_by_id(target_id);
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        cx.notify();
    }

    /// 更新指定用户消息的投递状态徽标。
    pub(in crate::app::ai) fn set_user_delivery(
        &mut self,
        id: &str,
        delivery: UserMessageDelivery,
        cx: &mut Context<Self>,
    ) {
        if self.model.set_user_delivery(id, delivery) {
            cx.notify();
        }
    }

    /// 切换指定卡片或输出块的展开/折叠状态。
    pub(in crate::app::ai) fn toggle_expanded(&mut self, id: String, cx: &mut Context<Self>) {
        self.model.toggle_expanded(id);
        cx.emit(MessageStreamEvent::ViewStateChanged);
        cx.notify();
    }

    /// 仅原地追加流式文本/思考增量并局部重绘末尾子实体（零历史块重绘、零全量列表拷贝）。
    pub(in crate::app::ai) fn apply_streaming_delta(
        &mut self,
        is_reasoning: bool,
        delta: &str,
        cx: &mut Context<Self>,
    ) {
        let delivery_cleared = self.model.apply_streaming_delta(is_reasoning, delta);
        if self
            .streaming_tail
            .read(cx)
            .matches_streaming_kind(is_reasoning)
        {
            let appended = self
                .streaming_tail
                .update(cx, |tail, cx| tail.append_delta(is_reasoning, delta, cx));
            if appended {
                if delivery_cleared || self.note_new_progress() {
                    cx.notify();
                }
                self.follow_stream_bottom();
                return;
            }
        }
        self.refresh_block_cache();
        self.sync_streaming_tail(cx);
        self.follow_stream_bottom();
        cx.notify();
    }

    /// 低频跟随流式输出的底部，避免每个增量都触发布局或滚动相关重绘。
    fn follow_stream_bottom(&mut self) {
        if self.auto_scroll_locked {
            return;
        }
        let now = Instant::now();
        if self
            .last_follow_scroll
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(100))
        {
            return;
        }
        self.last_follow_scroll = Some(now);
        self.request_scroll_bottom();
    }

    /// 若最后一个可见块是正在流式输出的独立条目，返回其 `(item_idx, after_work_group)`。
    fn streaming_tail_block_info(&self) -> Option<(usize, bool)> {
        let blocks = self.block_cache.as_ref()?.blocks.as_slice();
        let last_pos = blocks.len().checked_sub(1)?;
        let DisplayBlock::Single(item_idx) = blocks[last_pos] else {
            return None;
        };
        let item = self.model.items().get(item_idx)?;
        let is_streaming = matches!(
            item,
            UiChatItem::Reasoning {
                streaming: true,
                ..
            } | UiChatItem::AssistantText {
                streaming: true,
                ..
            }
        );
        if !is_streaming {
            return None;
        }
        let after_work_group =
            last_pos > 0 && matches!(blocks[last_pos - 1], DisplayBlock::WorkGroup { .. });
        Some((item_idx, after_work_group))
    }

    fn refresh_block_cache(&mut self) {
        let group_running =
            self.is_running && !matches!(self.run_state, Some(AiRunState::AwaitingSettlement));
        let item_count = self.model.item_count();
        let group_revision = self.model.group_revision();
        if (self.block_cache.as_ref())
            .is_some_and(|cache| cache.is_fresh(item_count, group_running, group_revision))
        {
            return;
        }
        let blocks = group_chat_items(self.model.items(), group_running);
        self.block_cache = Some(MessageBlockCache {
            item_count,
            is_running: group_running,
            group_revision,
            blocks,
        });
    }

    fn cached_code_callbacks(&mut self, cx: &mut Context<Self>) -> CodeBlockCallbacks {
        if let Some(cb) = &self.code_callbacks {
            return cb.clone();
        }
        let cb = build_code_callbacks(cx.entity(), self.output_pages.clone());
        self.code_callbacks = Some(cb.clone());
        cb
    }
}
