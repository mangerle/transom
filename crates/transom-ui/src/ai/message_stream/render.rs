//! 消息流视图渲染：按实测行高虚拟化展示块、装配流式尾块/占位行与导航滚底容器。

use std::cell::Cell;
use std::collections::HashSet;

use chrono::{DateTime, Utc};
use gpui_kit::base::{ElementExt as _, v_flex};
use gpui_kit::*;

use super::MessageStreamView;
use super::virtual_scroll::{block_key, record_measured_height};
use std::rc::Rc;

use crate::app::ai::chat_column;
use crate::app::ai::empty_state::render_empty_state;
use crate::app::ai::markdown_blocks::CodeBlockCallbacks;
use crate::app::ai::message_stream_render::{
    SingleBlockRenderParams, StreamScrollParams, render_single_stream_block, render_status_banner,
    wrap_stream_with_nav_and_scroll,
};
use crate::app::ai::message_stream_types::{AiStatusBanner, MessageStreamEvent};
use crate::app::ai::stage::{run_state_label, stage_label};
use crate::app::ai::state::UiChatItem;
use crate::app::ai::task_bar::UiManagedTask;
use crate::app::ai::tool_output_scroll::ToolOutputSessions;
use crate::app::ai::turn_nav::collect_turn_nav_entries;
use crate::app::ai::work_group::{
    DisplayBlock, WorkGroupParams, WorkGroupReveal, render_work_group,
};
use crate::palette::Palette;
use crate::theme::tokens::space;

/// 单个可见块的渲染参数。
struct VirtualBlockParams<'a> {
    block_index: usize,
    block: &'a DisplayBlock,
    items: &'a [UiChatItem],
    blocks: &'a [DisplayBlock],
    expanded_cards: &'a HashSet<String>,
    copied_key: Option<&'a str>,
    has_active_terminal: bool,
    now: DateTime<Utc>,
    managed_tasks: &'a [UiManagedTask],
    code_callbacks: CodeBlockCallbacks,
    palette: &'a Palette,
    view: Entity<MessageStreamView>,
    active_stage_label: Option<&'a str>,
    live_elapsed: Option<u64>,
    tool_outputs: ToolOutputSessions,
    details_reveal: Option<WorkGroupReveal>,
    reduce_motion: bool,
}

fn render_virtual_block(params: VirtualBlockParams<'_>) -> AnyElement {
    match params.block {
        DisplayBlock::Single(item_index) => render_single_stream_block(SingleBlockRenderParams {
            block_index: params.block_index,
            item_index: *item_index,
            items: params.items,
            blocks: params.blocks,
            expanded_cards: params.expanded_cards,
            copied_key: params.copied_key,
            has_active_terminal: params.has_active_terminal,
            now: params.now,
            managed_tasks: params.managed_tasks,
            code_callbacks: params.code_callbacks,
            palette: params.palette,
            view: params.view,
            tool_outputs: params.tool_outputs,
            reduce_motion: params.reduce_motion,
        }),
        DisplayBlock::WorkGroup {
            id,
            start,
            end,
            in_progress,
        } => {
            let view = params.view;
            let regen_view = view.clone();
            let fork_view = view.clone();
            render_work_group(
                WorkGroupParams {
                    id,
                    items: &params.items[*start..*end],
                    in_progress: *in_progress,
                    expanded_cards: params.expanded_cards,
                    active_focus: params.active_stage_label,
                    live_elapsed_secs: params.live_elapsed,
                    copied_key: params.copied_key,
                    has_active_terminal: params.has_active_terminal,
                    now: params.now,
                    managed_tasks: params.managed_tasks,
                    p: params.palette,
                    tool_outputs: params.tool_outputs,
                    details_reveal: params.details_reveal,
                    reduce_motion: params.reduce_motion,
                    on_regenerate: Some(Rc::new(move |entry_id, _, cx| {
                        regen_view.update(cx, |_, cx| {
                            cx.emit(MessageStreamEvent::RegenerateMessage(entry_id));
                        });
                    })),
                    on_fork: Some(Rc::new(move |entry_id, _, cx| {
                        fork_view.update(cx, |_, cx| {
                            cx.emit(MessageStreamEvent::ForkConversation(entry_id));
                        });
                    })),
                },
                move |tid, _, cx| {
                    view.update(cx, |_, cx| {
                        cx.emit(MessageStreamEvent::ToggleCard(tid));
                    });
                },
                params.code_callbacks,
            )
        }
    }
}

impl Render for MessageStreamView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::from(cx);
        let p = &p;
        let reduce_motion = cx.reduce_motion();
        let layout = self.resolve_virtual_window(self.scroll_handle.bounds().size.height);
        let height_changed = Rc::new(Cell::new(false));

        let mut msg_list = v_flex()
            .id("ai-msg-stream")
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .h_full()
            .px(rems(space::LG))
            .pt(rems(space::MD))
            .pb(rems(space::LG))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                this.handle_scroll_event(event, cx);
            }));

        let mut nav_entries = Vec::new();
        let lifecycle_label = match self.run_state {
            Some(state @ transom_core::AiRunState::Cancelling)
            | Some(state @ transom_core::AiRunState::AwaitingSettlement) => run_state_label(&state),
            Some(state @ transom_core::AiRunState::Accepted) if self.active_stage.is_none() => {
                run_state_label(&state)
            }
            _ => None,
        };
        let active_stage_label =
            lifecycle_label.or_else(|| self.active_stage.as_ref().map(stage_label));
        let live_elapsed = self.run_started_at.map(|time| time.elapsed().as_secs());
        if self.model.is_empty() {
            let v_quick = cx.entity();
            msg_list = msg_list.child(render_empty_state(
                self.active_acp.as_ref().map(|(id, _)| id.as_str()),
                self.active_acp.as_ref().map(|(_, name)| name.as_str()),
                self.has_active_terminal,
                p,
                move |prompt, _, cx| {
                    v_quick.update(cx, |_, cx| {
                        cx.emit(MessageStreamEvent::SendQuickPrompt(prompt));
                    });
                },
            ));
        } else {
            let code_callbacks = self.cached_code_callbacks(cx);
            let items = self.model.items();
            let expanded_cards = self.model.expanded_cards();
            let blocks = self
                .block_cache
                .as_ref()
                .map(|cache| cache.blocks.as_slice())
                .unwrap_or(&[]);
            nav_entries = collect_turn_nav_entries(items, blocks);
            let frame_now = chrono::Utc::now();
            let has_streaming_tail = self.streaming_tail_block_info().is_some();
            let copied_key = self.copied_key.as_deref();
            let has_active_terminal = self.has_active_terminal;

            if layout.top_spacer > px(0.5) {
                msg_list = msg_list.child(div().w_full().h(layout.top_spacer).flex_shrink_0());
            }
            for block_idx in layout.start..layout.end {
                let Some(block) = blocks.get(block_idx) else {
                    continue;
                };
                let is_streaming_tail = has_streaming_tail && block_idx + 1 == blocks.len();
                let details_reveal = if let DisplayBlock::WorkGroup { id, .. } = block {
                    let expanded = expanded_cards.contains(id);
                    if reduce_motion {
                        None
                    } else {
                        let progress = self.sample_workgroup_reveal(id, expanded, window, cx);
                        (expanded || progress > 0.001).then(|| WorkGroupReveal {
                            id: id.clone(),
                            progress,
                        })
                    }
                } else {
                    None
                };
                let el = if is_streaming_tail {
                    self.streaming_tail.clone().into_any_element()
                } else {
                    render_virtual_block(VirtualBlockParams {
                        block_index: block_idx,
                        block,
                        items,
                        blocks,
                        expanded_cards,
                        copied_key,
                        has_active_terminal,
                        now: frame_now,
                        managed_tasks: &self.managed_tasks,
                        code_callbacks: code_callbacks.clone(),
                        palette: p,
                        view: cx.entity(),
                        active_stage_label: active_stage_label.as_deref(),
                        live_elapsed,
                        tool_outputs: self.tool_outputs.clone(),
                        details_reveal,
                        reduce_motion,
                    })
                };
                let measure_key = block_key(block, items).to_owned();
                let height_cache = self.height_cache.clone();
                let request_refresh = !is_streaming_tail;
                let height_changed_flag = height_changed.clone();
                msg_list = msg_list.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .pb(rems(space::MD))
                        .child(chat_column(el))
                        .on_prepaint(move |bounds, window, _| {
                            let changed = record_measured_height(
                                &height_cache,
                                &measure_key,
                                bounds.size.height,
                                request_refresh,
                                window,
                            );
                            if changed && request_refresh {
                                height_changed_flag.set(true);
                            }
                        }),
                );
            }
            if layout.bottom_spacer > px(0.5) {
                msg_list = msg_list.child(div().w_full().h(layout.bottom_spacer).flex_shrink_0());
            }
        }

        msg_list = msg_list.child(chat_column(self.pending_reply.clone()));
        if let Some(banner) = &self.status_banner {
            let view = matches!(banner, AiStatusBanner::Paused(_)).then(|| cx.entity());
            msg_list = msg_list.child(
                div()
                    .w_full()
                    .pt(rems(space::MD))
                    .child(chat_column(render_status_banner(banner, view, p))),
            );
        }

        let mut wrapper = wrap_stream_with_nav_and_scroll(
            msg_list.into_any_element(),
            StreamScrollParams {
                nav_entries: &nav_entries,
                scroll_handle: &self.scroll_handle,
                following_bottom: self.follows_bottom(),
                show_new_progress: self.is_running
                    && self.auto_scroll_locked
                    && self.has_new_progress,
                active_nav_dot: self.active_nav_dot,
                hovered_nav_dot: self.hovered_nav_dot,
                nav_overview_open: self.nav_overview_open,
                conversation_title: self.conversation_title.as_deref(),
                top_visible_block: layout.top_visible_block.unwrap_or(0),
                p,
            },
            cx.entity(),
        );
        // 在容器末尾挂载预绘制钩子：此时 msg_list 已消费 scroll_to_bottom 且各块高度已测量。
        // 若本帧高度已稳定，则在下一帧按请求序号消费标志，避免空闲态持续粘底。
        if let Some(request_id) = self.scroll_to_bottom_request {
            let view = cx.entity();
            wrapper = wrapper.on_prepaint(move |_, window, _| {
                if height_changed.get() {
                    return;
                }
                window.on_next_frame(move |_, cx| {
                    view.update(cx, |this, _| {
                        this.complete_scroll_bottom_request(request_id);
                    });
                });
            });
        }
        wrapper
    }
}
