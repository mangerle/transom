//! AI 实时任务清单卡片与底部实时活动状态行。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::*;
use transom_core::{AiPlanDto, AiPlanStepStatus};
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::app::ai::cards::work_group::format_running_focus;
use crate::app::ai::metrics::format_duration_zh;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 实时任务清单卡片渲染参数。
pub(in crate::app::ai) struct PlanCardParams<'a> {
    pub(in crate::app::ai) plan: Option<&'a AiPlanDto>,
    pub(in crate::app::ai) focus: Option<&'a str>,
    pub(in crate::app::ai) elapsed_secs: Option<u64>,
    pub(in crate::app::ai) expanded: bool,
    pub(in crate::app::ai) p: &'a Palette,
}

/// 渲染实时原地更新的任务清单卡片；运行状态统一显示在步骤清单前的首行。
pub(in crate::app::ai) fn render_plan_card(
    params: PlanCardParams<'_>,
    on_toggle_expand: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let PlanCardParams {
        plan,
        focus,
        elapsed_secs,
        expanded,
        p,
    } = params;
    if !expanded {
        return div().into_any_element();
    }
    let mut container = v_flex().w_full().gap(rems(space::XS));

    if let Some(plan) = plan
        && !plan.steps.is_empty()
    {
        let done_count = plan
            .steps
            .iter()
            .filter(|s| s.status == AiPlanStepStatus::Done)
            .count();
        let total = plan.steps.len();
        let ratio = (done_count as f32 / total as f32).clamp(0.0, 1.0);
        let heading = plan
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| rust_i18n::t!("ai.plan_title").to_string());

        let mut card = v_flex()
            .w_full()
            .p(rems(space::SM))
            .gap(rems(space::XS))
            .rounded(p.radius.md)
            .bg(p.surface.floating)
            .shadow_xs()
            .border_1()
            .border_color(p.divider(p.border))
            .child(
                h_flex()
                    .id("ai-plan-header")
                    .justify_between()
                    .items_center()
                    .cursor_pointer()
                    .on_click(move |_, w, cx| on_toggle_expand(w, cx))
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .child(heading),
                    )
                    .child(
                        h_flex()
                            .gap(px(6.0))
                            .items_center()
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded_full()
                                    .bg(p.secondary)
                                    .text_size(rems(typography::CAPTION))
                                    .text_color(p.text.muted)
                                    .child(format!("{done_count}/{total}")),
                            )
                            .child(div().text_color(p.text.muted).child(
                                AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_DOWN)).small(),
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(3.0))
                    .rounded_full()
                    .bg(p.secondary)
                    .overflow_hidden()
                    .child(div().h_full().w(relative(ratio)).bg(p.primary)),
            );

        if let Some(focus) = focus.map(str::trim).filter(|focus| !focus.is_empty()) {
            let elapsed = elapsed_secs
                .filter(|secs| *secs > 0)
                .map(|secs| format_duration_zh(secs.saturating_mul(1000)))
                .unwrap_or_default();
            let mut status_row = h_flex()
                .w_full()
                .gap(px(6.0))
                .items_center()
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded_full()
                        .bg(p.tone.primary_subtle)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Spinner::new().xsmall().color(p.primary)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(rems(typography::CAPTION))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.foreground)
                        .child(format_running_focus(focus)),
                );
            if !elapsed.is_empty() {
                status_row = status_row.child(
                    div()
                        .flex_shrink_0()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(elapsed),
                );
            }
            card = card.child(status_row);
        }

        for step in &plan.steps {
            let (icon, icon_color, text_color, weight) = match step.status {
                AiPlanStepStatus::Done => {
                    (UiIcon::CHECK, p.success, p.text.muted, FontWeight::NORMAL)
                }
                AiPlanStepStatus::InProgress => (
                    UiIcon::REFRESH,
                    p.primary,
                    p.foreground,
                    FontWeight::SEMIBOLD,
                ),
                AiPlanStepStatus::Failed => (UiIcon::ERROR, p.danger, p.danger, FontWeight::NORMAL),
                AiPlanStepStatus::Pending => (
                    UiIcon::PAUSE,
                    p.text.muted,
                    p.muted_foreground,
                    FontWeight::NORMAL,
                ),
            };
            card = card.child(
                h_flex()
                    .w_full()
                    .gap(rems(space::XS))
                    .items_center()
                    .child(
                        div()
                            .text_color(icon_color)
                            .child(AppIconElement::new(AppIcon::Ui(icon)).small()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(rems(typography::CAPTION))
                            .font_weight(weight)
                            .text_color(text_color)
                            .child(step.text.clone()),
                    ),
            );
        }
        container = container.child(card);
    }

    container.into_any_element()
}

pub(in crate::app::ai) use super::plan_status::{
    StatusPillsParams, render_running_focus_bar, render_scroll_bottom_button,
    render_status_pills_row,
};
