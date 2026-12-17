//! 工具卡片图标映射、子代理任务块与主机对比结果渲染。

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, DomainIcon, UiIcon};

use crate::app::ai::activity::activity_indicator;
use crate::app::ai::cards::ChatItemRenderParams;
use crate::app::ai::markdown_blocks::CodeBlockCallbacks;
use crate::app::ai::output_pages::{LIVE_OUTPUT_TAIL_LINES, bounded_output_tail};
use crate::app::ai::tool_output_scroll::ToolOutputState;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

pub(in crate::app::ai) type ToggleOutputFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// 运行中工具卡片折叠预览参数。
pub(in crate::app::ai) struct LiveToolBoxParams<'a> {
    pub(in crate::app::ai) id: &'a str,
    pub(in crate::app::ai) is_cmd: bool,
    pub(in crate::app::ai) summary: &'a str,
    pub(in crate::app::ai) tool_name: &'a str,
    pub(in crate::app::ai) output: &'a str,
    pub(in crate::app::ai) subagent_task: Option<&'a crate::app::ai::task_bar::UiManagedTask>,
    pub(in crate::app::ai) output_state: &'a ToolOutputState,
    pub(in crate::app::ai) reduce_motion: bool,
    pub(in crate::app::ai) p: &'a Palette,
}

/// 渲染运行中工具卡片的自动跟随输出预览框。
pub(in crate::app::ai) fn render_live_tool_box(params: LiveToolBoxParams<'_>) -> AnyElement {
    let LiveToolBoxParams {
        id,
        is_cmd,
        summary,
        tool_name,
        output,
        subagent_task,
        output_state,
        reduce_motion,
        p,
    } = params;
    let live_handle = output_state.scroll_handle();
    let live_state = output_state.clone();
    let mut live_box = v_flex()
        .id(SharedString::from(format!("ai-tool-live-{id}")))
        .w_full()
        .max_h(rems(7.5))
        .track_scroll(&live_handle)
        .overflow_y_scrollbar()
        .on_scroll(move |event, _, cx| {
            cx.stop_propagation();
            live_state.on_scroll(event);
        })
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::XXS))
        .rounded(p.radius.md)
        .bg(p.secondary)
        .border_1()
        .border_color(p.primary.opacity(0.3))
        .font_family("monospace")
        .text_size(rems(typography::CAPTION));
    if is_cmd && !summary.trim().is_empty() {
        live_box = live_box.child(div().text_color(p.text.muted).child(format!("$ {summary}")));
    }
    let live_output = if tool_name == "delegate_task"
        && output.trim().is_empty()
        && let Some(sub) = subagent_task
    {
        let tail: Vec<&str> = sub.log.lines().rev().take(4).collect();
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    } else {
        bounded_output_tail(output, LIVE_OUTPUT_TAIL_LINES)
    };
    if live_output.trim().is_empty() {
        live_box = live_box.child(
            h_flex()
                .gap(rems(space::XS))
                .items_center()
                .child(activity_indicator(reduce_motion, false, p.primary))
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.tool_waiting_output").to_string()),
                ),
        );
    } else {
        live_box = live_box.child(div().text_color(p.foreground).child(live_output));
    }
    live_box.into_any_element()
}

pub(in crate::app::ai) fn tool_row_icon(tool_name: &str) -> AppIcon {
    match tool_name {
        "remote_exec" | "remote_exec_bulk" | "container_ops" => {
            AppIcon::Domain(DomainIcon::TERMINAL)
        }
        "remote_fs" | "transfer_file" | "read_output" => AppIcon::Ui(UiIcon::LIST_FILES),
        "session_catalog" => AppIcon::Ui(UiIcon::WEB_SERVER),
        "workspace_control" => AppIcon::Ui(UiIcon::LAYOUT),
        "delegate_task" => AppIcon::Ui(UiIcon::DATAFLOW),
        "compare_hosts" => AppIcon::Ui(UiIcon::DIFF),
        "search_knowledge" => AppIcon::Ui(UiIcon::SEARCH),
        _ => AppIcon::Ui(UiIcon::DEPENDENCIES),
    }
}

pub(in crate::app::ai) fn render_subagent_task_block(
    params: &ChatItemRenderParams<'_>,
    on_toggle_full: ToggleOutputFn,
    code: &CodeBlockCallbacks,
    p: &Palette,
) -> Option<AnyElement> {
    let sub = params.subagent_task?;
    let (st_label, st_color) = match sub.dto.status {
        transom_core::AiManagedTaskStatus::Running => (
            rust_i18n::t!("ai.subagent_status_running").to_string(),
            p.primary,
        ),
        transom_core::AiManagedTaskStatus::Succeeded => (
            rust_i18n::t!("ai.subagent_status_succeeded").to_string(),
            p.success,
        ),
        transom_core::AiManagedTaskStatus::Failed => (
            rust_i18n::t!("ai.subagent_status_failed").to_string(),
            p.danger,
        ),
        transom_core::AiManagedTaskStatus::Cancelled => (
            rust_i18n::t!("ai.subagent_status_cancelled").to_string(),
            p.text.muted,
        ),
    };
    let mut col = v_flex().w_full().gap(rems(space::XS)).child(
        h_flex()
            .w_full()
            .px(rems(space::XS))
            .py(rems(space::XS))
            .justify_between()
            .items_center()
            .rounded(p.radius.sm)
            .bg(p.surface.floating)
            .border_1()
            .border_color(p.divider(p.border))
            .child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(st_color)
                    .font_weight(FontWeight::MEDIUM)
                    .child(
                        rust_i18n::t!(
                            "ai.subagent_target_line",
                            status = st_label.as_str(),
                            target = sub.dto.target_label.as_str()
                        )
                        .to_string(),
                    ),
            )
            .child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(sub.dto.task_id.clone()),
            ),
    );
    if !sub.log.trim().is_empty() {
        col = col.child(crate::app::ai::diff_view::render_log_output(
            crate::app::ai::diff_view::LogOutputParams {
                id: &sub.dto.task_id,
                output: &sub.log,
                show_full: params.full_output_expanded,
                prefer_tail: false,
                p,
                on_toggle_full,
                pages: &code.pages,
                on_page: code.on_page.clone(),
            },
        ));
    }
    Some(col.into_any_element())
}

pub(in crate::app::ai) fn render_compare_equal_banner(p: &Palette) -> AnyElement {
    h_flex()
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::COMPACT))
        .gap(rems(space::COMPACT))
        .items_center()
        .rounded(p.radius.sm)
        .bg(p.success.opacity(0.10))
        .border_1()
        .border_color(p.success.opacity(0.28))
        .child(
            div()
                .text_color(p.success)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHECK)).small()),
        )
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.success)
                .child(rust_i18n::t!("ai.tool_compare_equal").to_string()),
        )
        .into_any_element()
}

pub(in crate::app::ai) type SubagentActionFn = Rc<dyn Fn(String, String, &mut Window, &mut App)>;

pub(in crate::app::ai) fn render_subagent_footer_actions(
    id: &str,
    task_id: &str,
    p: &Palette,
    on_action: SubagentActionFn,
) -> (AnyElement, AnyElement) {
    let tid_f = task_id.to_owned();
    let tid_s = task_id.to_owned();
    let on_f = on_action.clone();
    let on_s = on_action;
    let followup_btn = h_flex()
        .id(SharedString::from(format!("ai-sub-steer-{id}")))
        .px(rems(space::COMPACT))
        .py(rems(space::XXS))
        .gap(rems(space::XS))
        .items_center()
        .rounded(p.radius.sm)
        .border_1()
        .border_color(p.primary.opacity(0.45))
        .bg(p.surface.floating)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .tooltip(|w, cx| {
            gpui_kit::component::tooltip::Tooltip::new(
                rust_i18n::t!("ai.subagent_followup_tooltip").to_string(),
            )
            .build(w, cx)
        })
        .on_click(move |_, w, cx| {
            on_f("followup".to_owned(), tid_f.clone(), w, cx);
        })
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.primary)
                .child(rust_i18n::t!("ai.subagent_followup_btn").to_string()),
        )
        .into_any_element();
    let stop_btn = h_flex()
        .id(SharedString::from(format!("ai-sub-stop-{id}")))
        .px(rems(space::COMPACT))
        .py(rems(space::XXS))
        .gap(rems(space::XS))
        .items_center()
        .rounded(p.radius.sm)
        .border_1()
        .border_color(p.danger.opacity(0.45))
        .bg(p.surface.floating)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .on_click(move |_, w, cx| {
            on_s("stop".to_owned(), tid_s.clone(), w, cx);
        })
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.danger)
                .child(rust_i18n::t!("ai.subagent_stop_btn").to_string()),
        )
        .into_any_element();
    (followup_btn, stop_btn)
}
