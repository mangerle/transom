//! AI 对话侧边轮次导航导轨与双形态预览浮层（总览清单 + 单轮详情卡）。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::turn_nav::{TurnNavEntry, format_overview_subtitle, format_turn_time};
use crate::palette::Palette;
use crate::theme::tokens::space;

/// 轮次导航渲染参数。
pub(super) struct TurnNavRenderParams<'a> {
    pub(super) entries: &'a [TurnNavEntry],
    pub(super) active_idx: Option<usize>,
    pub(super) hovered_idx: Option<usize>,
    pub(super) overview_open: bool,
    pub(super) conversation_title: Option<&'a str>,
    pub(super) p: &'a Palette,
}

/// 轮次导航交互回调集合。
#[derive(Clone)]
pub(super) struct TurnNavCallbacks<Jump, Hover, Overview> {
    pub(super) on_jump: Jump,
    pub(super) on_hover_dot: Hover,
    pub(super) on_toggle_overview: Overview,
}

/// 渲染消息流左侧的纵向圆点/竖胶囊轨道及悬停浮层。
pub(super) fn render_turn_nav_rail<Jump, Hover, Overview>(
    params: TurnNavRenderParams<'_>,
    callbacks: TurnNavCallbacks<Jump, Hover, Overview>,
) -> AnyElement
where
    Jump: Fn(usize, usize, &mut Window, &mut App) + Clone + 'static,
    Hover: Fn(Option<usize>, &mut Window, &mut App) + Clone + 'static,
    Overview: Fn(bool, &mut Window, &mut App) + Clone + 'static,
{
    let TurnNavRenderParams {
        entries,
        active_idx,
        hovered_idx,
        overview_open,
        conversation_title,
        p,
    } = params;
    let total = entries.len();
    let active = active_idx.unwrap_or_else(|| total.saturating_sub(1));

    let overview_trigger =
        render_overview_trigger(overview_open, p, callbacks.on_toggle_overview.clone());
    let mut dots = v_flex().items_center().gap(px(5.0));

    for (idx, entry) in entries.iter().enumerate() {
        let is_active = idx == active;
        let is_hovered = hovered_idx == Some(idx);
        let is_latest = idx + 1 == total;
        let is_tall = entry.weight >= 3;
        let block_idx = entry.block_idx;
        let jump = callbacks.on_jump.clone();
        let hover = callbacks.on_hover_dot.clone();

        let (dot_w, dot_h) = if is_tall {
            (
                if is_hovered || is_active {
                    px(5.5)
                } else {
                    px(4.5)
                },
                px(12.0),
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

        dots = dots.child(
            h_flex()
                .id(("ai-turn-dot", idx))
                .w(px(18.0))
                .h(if is_tall { px(16.0) } else { px(11.0) })
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_hover(move |&entered, w, cx| {
                    if entered {
                        hover(Some(idx), w, cx);
                    }
                })
                .on_click(move |_, w, cx| jump(idx, block_idx, w, cx))
                .child(div().w(dot_w).h(dot_h).rounded_full().bg(dot_color)),
        );
    }

    let hover_leave = callbacks.on_hover_dot.clone();
    let overview_leave = callbacks.on_toggle_overview.clone();
    let mut rail_root = h_flex()
        .id("ai-turn-nav-root")
        .relative()
        .h_full()
        .items_center()
        .pl(px(4.0))
        .on_hover(move |&entered, w, cx| {
            if !entered {
                hover_leave(None, w, cx);
                overview_leave(false, w, cx);
            }
        })
        .child(
            v_flex()
                .w(px(20.0))
                .py(rems(space::SM))
                .gap(px(6.0))
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(overview_trigger)
                .child(dots),
        );

    if overview_open {
        let card = render_overview_card(
            entries,
            active,
            conversation_title,
            p,
            callbacks.on_jump.clone(),
            callbacks.on_toggle_overview,
        );
        rail_root = rail_root.child(div().pl(px(6.0)).child(card));
    } else if let Some(h_idx) = hovered_idx
        && let Some(entry) = entries.get(h_idx)
    {
        let card = render_single_turn_card(entry, total, p);
        rail_root = rail_root.child(div().pl(px(6.0)).child(card));
    }

    rail_root.into_any_element()
}

fn render_overview_trigger(
    overview_open: bool,
    p: &Palette,
    on_toggle_overview: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let hover_cb = on_toggle_overview.clone();
    let click_cb = on_toggle_overview;
    h_flex()
        .id("ai-turn-nav-overview-trigger")
        .w(px(18.0))
        .h(px(18.0))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .on_hover(move |&entered, w, cx| {
            if entered {
                hover_cb(true, w, cx);
            }
        })
        .on_click(move |_, w, cx| {
            click_cb(!overview_open, w, cx);
        })
        .child(
            div()
                .w(px(5.5))
                .h(px(14.0))
                .rounded_full()
                .bg(if overview_open {
                    p.foreground
                } else {
                    p.text.muted
                }),
        )
        .into_any_element()
}

/// 图二风格：悬停单个圆点时展示用户提问标题、助手回复摘要与底部页码/时间。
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

/// 图一风格：悬停/点击顶部总览竖条时展示整场对话的轮次时间轴目录。
fn render_overview_card(
    entries: &[TurnNavEntry],
    active: usize,
    conversation_title: Option<&str>,
    p: &Palette,
    on_jump: impl Fn(usize, usize, &mut Window, &mut App) + Clone + 'static,
    on_close: impl Fn(bool, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let title = conversation_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| rust_i18n::t!("ai.untitled_conversation").to_string());
    let subtitle = format_overview_subtitle(entries);

    let mut list = v_flex()
        .id("ai-turn-nav-overview-list")
        .w_full()
        .max_h(px(300.0))
        .overflow_y_scroll()
        .gap(px(1.0));

    for (idx, entry) in entries.iter().enumerate() {
        let is_active = idx == active;
        let block_idx = entry.block_idx;
        let time_text = format_turn_time(entry.timestamp);
        let jump = on_jump.clone();
        let close = on_close.clone();
        list = list.child(
            h_flex()
                .id(("ai-turn-overview-row", idx))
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
                    close(false, w, cx);
                    jump(idx, block_idx, w, cx);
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
