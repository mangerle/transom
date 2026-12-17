//! AI 中间工作过程（思考、过渡说明与工具调用）自动分组与可折叠进度块渲染。

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::base::{MotionReveal, h_flex, v_flex};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::app::ai::activity::activity_indicator;
use crate::app::ai::cards::{
    ChatItemCallbacks, ChatItemRenderParams, EntryActionCallback, render_chat_item,
};
use crate::app::ai::markdown_blocks::CodeBlockCallbacks;
use crate::app::ai::metrics::format_duration_zh;
use crate::app::ai::state::UiChatItem;
use crate::app::ai::tool_output_scroll::ToolOutputSessions;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

pub(in crate::app::ai) use super::work_group_model::{
    DisplayBlock, MessageBlockCache, chat_item_id, find_subagent_task, format_running_focus,
    group_chat_items,
};

/// 工作组展开/折叠过渡参数（由消息流渲染时按 Presence 采样进度）。
#[derive(Clone, Debug)]
pub(in crate::app::ai) struct WorkGroupReveal {
    pub(in crate::app::ai) id: String,
    pub(in crate::app::ai) progress: f32,
}

/// 渲染工作块渲染参数。
pub(in crate::app::ai) struct WorkGroupParams<'a> {
    pub(in crate::app::ai) id: &'a str,
    pub(in crate::app::ai) items: &'a [UiChatItem],
    pub(in crate::app::ai) in_progress: bool,
    pub(in crate::app::ai) expanded_cards: &'a HashSet<String>,
    pub(in crate::app::ai) active_focus: Option<&'a str>,
    pub(in crate::app::ai) live_elapsed_secs: Option<u64>,
    pub(in crate::app::ai) copied_key: Option<&'a str>,
    pub(in crate::app::ai) has_active_terminal: bool,
    pub(in crate::app::ai) now: chrono::DateTime<chrono::Utc>,
    pub(in crate::app::ai) managed_tasks: &'a [crate::app::ai::task_bar::UiManagedTask],
    pub(in crate::app::ai) p: &'a Palette,
    pub(in crate::app::ai) tool_outputs: ToolOutputSessions,
    pub(in crate::app::ai) details_reveal: Option<WorkGroupReveal>,
    pub(in crate::app::ai) reduce_motion: bool,
    pub(in crate::app::ai) on_regenerate: Option<EntryActionCallback>,
    pub(in crate::app::ai) on_fork: Option<EntryActionCallback>,
}

/// 渲染可折叠的中间工作块（运行中显示实时进度条，完成后折叠为单行摘要）。
pub(in crate::app::ai) fn render_work_group(
    params: WorkGroupParams<'_>,
    on_toggle_id: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    code_callbacks: CodeBlockCallbacks,
) -> AnyElement {
    let p = params.p;
    let on_regenerate = params
        .on_regenerate
        .clone()
        .unwrap_or_else(|| Rc::new(|_, _, _| {}));
    let on_fork = params
        .on_fork
        .clone()
        .unwrap_or_else(|| Rc::new(|_, _, _| {}));
    let stats = summarize_work_group_stats(params.items);
    let expanded = params.expanded_cards.contains(params.id);
    let chevron = if expanded {
        UiIcon::CHEVRON_DOWN
    } else {
        UiIcon::CHEVRON_RIGHT
    };

    let header_text = if params.in_progress {
        let focus = params
            .active_focus
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rust_i18n::t!("ai.working_default").to_string());
        let elapsed = params
            .live_elapsed_secs
            .map(|s| format_duration_zh(s.saturating_mul(1000)))
            .unwrap_or_default();
        let base = format_running_focus(&focus);
        if elapsed.is_empty() {
            base
        } else {
            format!("{base}  {elapsed}")
        }
    } else {
        let dur = if stats.duration_ms >= 1000 {
            format_duration_zh(stats.duration_ms)
        } else {
            "< 1s".to_owned()
        };
        let base = rust_i18n::t!("ai.worked_for", duration = dur).to_string();
        let compact = summarize_work_group_compact(params.items);
        if compact.is_empty() {
            base
        } else {
            format!("{base} · {compact}")
        }
    };

    let gid = params.id.to_owned();
    let toggle_self = on_toggle_id.clone();
    let mut header = h_flex()
        .id(SharedString::from(format!("ai-wg-{}", params.id)))
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .justify_between()
        .items_center()
        .rounded(p.radius.md)
        .bg(if params.in_progress {
            p.tone.primary_subtle
        } else {
            p.surface.ghost
        })
        .border_1()
        .border_color(if params.in_progress {
            p.primary.opacity(0.28)
        } else {
            p.stroke.faint
        })
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.faint))
        .on_click(move |_, w, cx| toggle_self(gid.clone(), w, cx));

    let mut left_head = h_flex()
        .flex_1()
        .min_w_0()
        .gap(rems(space::COMPACT))
        .items_center()
        .overflow_hidden();
    if params.in_progress {
        left_head = left_head.child(div().flex_shrink_0().child(activity_indicator(
            params.reduce_motion,
            true,
            p.primary,
        )));
    } else {
        let dot_color = if stats.failed > 0 {
            p.danger
        } else {
            p.success
        };
        left_head = left_head.child(
            div()
                .flex_shrink_0()
                .w(rems(space::COMPACT))
                .h(rems(space::COMPACT))
                .rounded_full()
                .bg(dot_color),
        );
    }
    header = header.child(
        left_head
            .child(
                div()
                    .truncate()
                    .text_size(rems(typography::CAPTION))
                    .text_color(if params.in_progress {
                        p.foreground
                    } else {
                        p.text.muted
                    })
                    .child(header_text),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(p.text.muted)
                    .child(AppIconElement::new(AppIcon::Ui(chevron)).small()),
            ),
    );

    if stats.total > 0 {
        header = header.child(render_work_group_stats(&stats, params.reduce_motion, p));
    }

    let mut wrapper = v_flex().w_full().gap(rems(space::XS)).child(header);
    let reveal = params.details_reveal.as_ref();
    if expanded || reveal.is_some() {
        let mut details = v_flex()
            .w_full()
            .ml(rems(space::SM))
            .pl(rems(space::SM))
            .py(rems(space::XS))
            .gap(rems(space::XS))
            .border_l_2()
            .border_color(if params.in_progress {
                p.primary.opacity(0.32)
            } else {
                p.stroke.subtle
            });
        if let Some((wg_icon, wg_label)) = summarize_tool_activity(params.items) {
            details = details.child(
                h_flex()
                    .px(rems(space::XS))
                    .py(rems(space::XXS))
                    .gap(rems(space::COMPACT))
                    .items_center()
                    .child(
                        div()
                            .text_color(p.text.muted)
                            .child(AppIconElement::new(wg_icon).small()),
                    )
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.text.muted)
                            .child(wg_label),
                    ),
            );
        }
        for item in params.items {
            let cid = chat_item_id(item).to_owned();
            let item_expanded = params.expanded_cards.contains(&cid);
            let full_key = format!("full-out-{cid}");
            let full_output_expanded = params.expanded_cards.contains(&full_key);
            let t = on_toggle_id.clone();
            let t_full = on_toggle_id.clone();
            let subagent_task = find_subagent_task(params.managed_tasks, item);
            details = details.child(render_chat_item(
                ChatItemRenderParams {
                    item,
                    expanded: item_expanded,
                    full_output_expanded,
                    copied_key: params.copied_key,
                    has_active_terminal: params.has_active_terminal,
                    now: params.now,
                    subagent_task,
                    show_streaming_hint: true,
                    show_model_meta: false,
                    p,
                    tool_outputs: params.tool_outputs.clone(),
                    reduce_motion: params.reduce_motion,
                },
                ChatItemCallbacks {
                    on_toggle_expand: Rc::new(move |w, cx| t(cid.clone(), w, cx)),
                    on_toggle_full_output: Rc::new(move |w, cx| t_full(full_key.clone(), w, cx)),
                    on_rollback: Rc::new(|_, _, _| {}),
                    on_preview_image: Rc::new(|_, _, _, _| {}),
                    on_regenerate: Rc::clone(&on_regenerate),
                    on_fork: Rc::clone(&on_fork),
                    code: code_callbacks.clone(),
                },
            ));
        }
        let details_el = details.into_any_element();
        let details_el = match reveal {
            Some(reveal) => MotionReveal::new(
                SharedString::from(format!("ai-wg-reveal-{}", reveal.id)),
                reveal.progress,
                details_el,
            )
            .into_any_element(),
            None => details_el,
        };
        wrapper = wrapper.child(details_el);
    }
    wrapper.into_any_element()
}

/// 渲染工作组实时成功、失败与运行中计数徽标。
fn render_work_group_stats(stats: &WorkGroupStats, reduce_motion: bool, p: &Palette) -> AnyElement {
    let mut row = h_flex()
        .flex_shrink_0()
        .gap(rems(space::COMPACT))
        .items_center();
    if stats.running > 0 {
        row = row.child(
            h_flex()
                .gap(rems(space::XS))
                .items_center()
                .child(activity_indicator(reduce_motion, false, p.primary))
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.primary)
                        .child(
                            rust_i18n::t!("ai.work_stats_running", count = stats.running)
                                .to_string(),
                        ),
                ),
        );
    }
    if stats.succeeded > 0 {
        row = row.child(
            h_flex()
                .gap(rems(space::XS))
                .items_center()
                .child(
                    div()
                        .text_color(p.success)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHECK)).small()),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(
                            rust_i18n::t!("ai.work_stats_ok", count = stats.succeeded).to_string(),
                        ),
                ),
        );
    }
    if stats.failed > 0 {
        row = row.child(
            h_flex()
                .gap(rems(space::XS))
                .items_center()
                .child(
                    div()
                        .text_color(p.danger)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::ERROR)).small()),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.danger)
                        .child(
                            rust_i18n::t!("ai.work_stats_failed", count = stats.failed).to_string(),
                        ),
                ),
        );
    }
    row.into_any_element()
}

use crate::app::ai::work_group_summary::{
    WorkGroupStats, summarize_tool_activity, summarize_work_group_compact,
    summarize_work_group_stats,
};
