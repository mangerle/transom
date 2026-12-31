//! AI 对话侧边轮次导航导轨与悬停预览浮层。
//!
//! 设计原理（Why）：
//! - 短对话每轮严格渲染一个圆点，保持克制且语义直观；
//! - 长对话前部超出窗口的旧轮次才自然聚合成竖胶囊；悬停单圆点显示单轮详情卡，
//!   悬停聚合竖胶囊才显示该组内的时间轴清单，不再额外摆放独立的“总览按钮”。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::turn_nav::{
    TurnNavEntry, TurnNavSlot, build_turn_nav_slots, format_group_subtitle, format_turn_time,
};
use crate::palette::Palette;
use crate::theme::tokens::space;

/// 轮次导航渲染参数。
pub(super) struct TurnNavRenderParams<'a> {
    pub(super) entries: &'a [TurnNavEntry],
    pub(super) active_idx: Option<usize>,
    pub(super) hovered_slot: Option<usize>,
    pub(super) conversation_title: Option<&'a str>,
    pub(super) p: &'a Palette,
}

/// 轮次导航交互回调集合。
#[derive(Clone)]
pub(super) struct TurnNavCallbacks<Jump, Hover> {
    pub(super) on_jump: Jump,
    pub(super) on_hover_slot: Hover,
}

/// 渲染消息流左侧的纵向圆点（或长对话前部聚合竖胶囊）轨道及悬停浮层。
pub(super) fn render_turn_nav_rail<Jump, Hover>(
    params: TurnNavRenderParams<'_>,
    callbacks: TurnNavCallbacks<Jump, Hover>,
) -> AnyElement
where
    Jump: Fn(usize, usize, &mut Window, &mut App) + Clone + 'static,
    Hover: Fn(Option<usize>, &mut Window, &mut App) + Clone + 'static,
{
    let TurnNavRenderParams {
        entries,
        active_idx,
        hovered_slot,
        conversation_title,
        p,
    } = params;
    let total = entries.len();
    let active = active_idx.unwrap_or_else(|| total.saturating_sub(1));
    let slots = build_turn_nav_slots(total);

    let mut track = v_flex()
        .w(px(20.0))
        .py(rems(space::SM))
        .gap(px(5.0))
        .items_center()
        .justify_center()
        .flex_shrink_0();

    for (slot_idx, slot) in slots.iter().copied().enumerate() {
        let is_active = slot.contains(active);
        let is_hovered = hovered_slot == Some(slot_idx);
        let is_latest = slot.contains(total.saturating_sub(1));
        let is_group = matches!(slot, TurnNavSlot::Group { .. });
        let target_idx = slot.primary_entry_idx();
        let target_block = entries
            .get(target_idx)
            .map(|e| e.block_idx)
            .unwrap_or_default();
        let jump = callbacks.on_jump.clone();
        let hover = callbacks.on_hover_slot.clone();

        let (dot_w, dot_h) = if is_group {
            (
                if is_hovered || is_active {
                    px(5.5)
                } else {
                    px(4.5)
                },
                px(14.0),
            )
        } else if is_hovered {
            (px(8.0), px(8.0))
        } else if is_active || is_latest {
            (px(6.5), px(6.5))
        } else {
            (px(5.0), px(5.0))
        };

        let dot_color = if is_hovered || (is_latest && is_active) {
            p.foreground
        } else if is_active {
            p.text.muted
        } else {
            p.stroke.subtle
        };

        track = track.child(
            h_flex()
                .id(("ai-turn-slot", slot_idx))
                .w(px(18.0))
                .h(if is_group { px(18.0) } else { px(11.0) })
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_hover(move |&entered, w, cx| {
                    if entered {
                        hover(Some(slot_idx), w, cx);
                    }
                })
                .on_click(move |_, w, cx| jump(target_idx, target_block, w, cx))
                .child(div().w(dot_w).h(dot_h).rounded_full().bg(dot_color)),
        );
    }

    let hover_leave = callbacks.on_hover_slot.clone();
    let mut rail_root = h_flex()
        .id("ai-turn-nav-root")
        .relative()
        .h_full()
        .items_center()
        .pl(px(4.0))
        .on_hover(move |&entered, w, cx| {
            if !entered {
                hover_leave(None, w, cx);
            }
        })
        .child(track);

    if let Some(slot_idx) = hovered_slot
        && let Some(slot) = slots.get(slot_idx).copied()
    {
        let card = match slot {
            TurnNavSlot::Single(entry_idx) => entries
                .get(entry_idx)
                .map(|entry| render_single_turn_card(entry, total, p)),
            TurnNavSlot::Group { start, end } => entries.get(start..end).map(|slice| {
                render_group_card(
                    slice,
                    start,
                    active,
                    conversation_title,
                    p,
                    callbacks.on_jump,
                    callbacks.on_hover_slot,
                )
            }),
        };
        if let Some(card) = card {
            rail_root = rail_root.child(div().pl(px(6.0)).child(card));
        }
    }

    rail_root.into_any_element()
}

/// 悬停单个圆点时展示用户提问标题、助手回复摘要与底部页码/时间。
fn render_single_turn_card(entry: &TurnNavEntry, total: usize, p: &Palette) -> AnyElement {
    let time_text = format_turn_time(entry.timestamp);
    v_flex()
        .w(px(280.0))
        .p_3()
        .gap_2()
        .rounded(px(12.0))
        .bg(p.popover)
        .border_1()
        .border_color(p.stroke.subtle)
        .shadow_lg()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.foreground)
                .line_height(px(19.0))
                .child(entry.preview.clone()),
        )
        .when(!entry.reply_preview.is_empty(), |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(p.muted_foreground)
                    .line_height(px(17.0))
                    .child(entry.reply_preview.clone()),
            )
        })
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .pt_0p5()
                .text_xs()
                .text_color(p.muted_foreground)
                .child(format!("{}/{}", entry.turn_no, total))
                .when(!time_text.is_empty(), |this| this.child(time_text)),
        )
        .into_any_element()
}

/// 悬停长对话聚合竖胶囊时展示该组轮次的时间轴清单。
fn render_group_card(
    group_entries: &[TurnNavEntry],
    start_idx: usize,
    active: usize,
    conversation_title: Option<&str>,
    p: &Palette,
    on_jump: impl Fn(usize, usize, &mut Window, &mut App) + Clone + 'static,
    on_hover_slot: impl Fn(Option<usize>, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let title = conversation_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| rust_i18n::t!("ai.untitled_conversation").to_string());
    let subtitle = format_group_subtitle(group_entries);

    let mut list = v_flex()
        .id("ai-turn-nav-group-list")
        .w_full()
        .max_h(px(300.0))
        .overflow_y_scroll()
        .gap(px(1.0));

    for (offset, entry) in group_entries.iter().enumerate() {
        let entry_idx = start_idx.saturating_add(offset);
        let is_active = entry_idx == active;
        let block_idx = entry.block_idx;
        let time_text = format_turn_time(entry.timestamp);
        let jump = on_jump.clone();
        let clear_hover = on_hover_slot.clone();
        list = list.child(
            h_flex()
                .id(("ai-turn-group-row", entry_idx))
                .w_full()
                .items_center()
                .gap_2()
                .px_1p5()
                .py_1()
                .rounded(p.radius.sm)
                .cursor_pointer()
                .when(is_active, |row| row.bg(p.surface.subtle))
                .hover(|style| style.bg(p.surface.hover))
                .on_click(move |_, w, cx| {
                    clear_hover(None, w, cx);
                    jump(entry_idx, block_idx, w, cx);
                })
                .when(!time_text.is_empty(), |row| {
                    row.child(
                        div()
                            .w(px(36.0))
                            .flex_none()
                            .text_xs()
                            .text_color(p.muted_foreground)
                            .child(time_text),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_xs()
                        .when(is_active, |el| el.font_weight(FontWeight::MEDIUM))
                        .text_color(p.foreground)
                        .child(entry.preview.clone()),
                ),
        );
    }

    v_flex()
        .w(px(320.0))
        .p_3()
        .gap_2()
        .rounded(px(12.0))
        .bg(p.popover)
        .border_1()
        .border_color(p.stroke.subtle)
        .shadow_lg()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted_foreground)
                        .child(subtitle),
                ),
        )
        .child(list)
        .into_any_element()
}
