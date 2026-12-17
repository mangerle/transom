//! 会话长期目标卡片：作为独立消息展示目标状态、时间线、预算进度、关联项与结束汇总。

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use transom_core::{AiGoal, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason, AiGoalTimelineKind};
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 目标卡片上的交互动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app::ai) enum GoalCardAction {
    Pause,
    Resume,
    Complete,
    Stop,
    Clear,
    Edit,
    Unlink(String),
}

/// 目标卡片交互回调类型。
pub(in crate::app::ai) type GoalActionCallback = Rc<dyn Fn(GoalCardAction, &mut Window, &mut App)>;

/// 目标卡片渲染参数。
pub(in crate::app::ai) struct GoalCardParams<'a> {
    pub(in crate::app::ai) goal: &'a AiGoal,
    pub(in crate::app::ai) p: &'a Palette,
    pub(in crate::app::ai) now_ms: u64,
}

/// 本地化目标状态标签。
pub(in crate::app::ai) fn goal_status_label(status: AiGoalStatus) -> String {
    match status {
        AiGoalStatus::Active => rust_i18n::t!("ai.goal_status_active").to_string(),
        AiGoalStatus::Paused => rust_i18n::t!("ai.goal_status_paused").to_string(),
        AiGoalStatus::Completed => rust_i18n::t!("ai.goal_status_completed").to_string(),
        AiGoalStatus::Stopped => rust_i18n::t!("ai.goal_status_stopped").to_string(),
    }
}

/// 本地化目标时间线事件标签。
pub(in crate::app::ai) fn goal_timeline_label(kind: AiGoalTimelineKind) -> String {
    match kind {
        AiGoalTimelineKind::Started => rust_i18n::t!("ai.goal_status_started").to_string(),
        AiGoalTimelineKind::Active => rust_i18n::t!("ai.goal_status_active").to_string(),
        AiGoalTimelineKind::Paused => rust_i18n::t!("ai.goal_status_paused").to_string(),
        AiGoalTimelineKind::Completed => rust_i18n::t!("ai.goal_status_completed").to_string(),
        AiGoalTimelineKind::Stopped => rust_i18n::t!("ai.goal_status_stopped").to_string(),
    }
}

/// 本地化停止原因说明。
pub(in crate::app::ai) fn goal_stop_reason_label(reason: &AiGoalStopReason) -> String {
    match reason {
        AiGoalStopReason::UserStopped => rust_i18n::t!("ai.goal_stop_user").to_string(),
        AiGoalStopReason::MaxTurns { limit } => {
            rust_i18n::t!("ai.goal_stop_max_turns", limit = *limit).to_string()
        }
        AiGoalStopReason::MaxDuration { limit_secs } => {
            rust_i18n::t!("ai.goal_stop_max_duration", limit = *limit_secs).to_string()
        }
    }
}

/// 将毫秒时长格式化为本地化短文本。
pub(in crate::app::ai) fn format_goal_duration(duration_ms: u64) -> String {
    let total_secs = duration_ms / 1000;
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        rust_i18n::t!("ai.dur_hours_mins_secs", h = hours, m = minutes, s = secs).to_string()
    } else if minutes > 0 {
        rust_i18n::t!("ai.dur_mins_secs", m = minutes, s = secs).to_string()
    } else {
        rust_i18n::t!("ai.dur_secs", s = secs).to_string()
    }
}

fn timeline_icon(kind: AiGoalTimelineKind) -> UiIcon {
    match kind {
        AiGoalTimelineKind::Started => UiIcon::RUN,
        AiGoalTimelineKind::Active => UiIcon::REFRESH,
        AiGoalTimelineKind::Paused => UiIcon::PAUSE,
        AiGoalTimelineKind::Completed => UiIcon::CHECK,
        AiGoalTimelineKind::Stopped => UiIcon::STOP,
    }
}

fn link_kind_label(kind: AiGoalLinkKind) -> String {
    match kind {
        AiGoalLinkKind::OperationGoal => rust_i18n::t!("ai.goal_kind_operation").to_string(),
        AiGoalLinkKind::TaskTicket => rust_i18n::t!("ai.goal_kind_ticket").to_string(),
    }
}

fn detail_line(label: String, value: &str, p: &Palette) -> Option<AnyElement> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    Some(
        h_flex()
            .w_full()
            .items_start()
            .gap(rems(space::XS))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.foreground)
                    .child(value.to_owned()),
            )
            .into_any_element(),
    )
}

fn action_button(
    id: &'static str,
    label: String,
    action: GoalCardAction,
    on_action: &GoalActionCallback,
) -> Button {
    let callback = on_action.clone();
    Button::new(id)
        .ghost()
        .xsmall()
        .label(label)
        .on_click(move |_, window, cx| callback(action.clone(), window, cx))
}

/// 渲染会话长期目标独立卡片。
pub(in crate::app::ai) fn render_goal_card(
    params: GoalCardParams<'_>,
    on_action: GoalActionCallback,
) -> AnyElement {
    let GoalCardParams { goal, p, now_ms } = params;
    let (accent, status_icon, status_label) = match goal.status {
        AiGoalStatus::Active => (p.primary, UiIcon::REFRESH, goal_status_label(goal.status)),
        AiGoalStatus::Paused => (p.warning, UiIcon::PAUSE, goal_status_label(goal.status)),
        AiGoalStatus::Completed => (p.success, UiIcon::CHECK, goal_status_label(goal.status)),
        AiGoalStatus::Stopped => (p.danger, UiIcon::STOP, goal_status_label(goal.status)),
    };
    let elapsed_ms = goal.elapsed_ms(now_ms);
    let latest = goal.timeline.last();
    let latest_label = latest
        .map(|event| goal_timeline_label(event.kind))
        .unwrap_or_else(|| goal_status_label(goal.status));
    let latest_icon = latest
        .map(|event| timeline_icon(event.kind))
        .unwrap_or(status_icon);
    let latest_detail = if goal.status == AiGoalStatus::Stopped {
        goal.stop_reason
            .as_ref()
            .map(goal_stop_reason_label)
            .or_else(|| latest.and_then(|event| event.detail.clone()))
    } else {
        latest.and_then(|event| event.detail.clone())
    };

    let card = v_flex()
        .w_full()
        .p(rems(space::SM))
        .gap(rems(space::XS))
        .rounded(p.radius.md)
        .bg(p.surface.floating)
        .shadow_xs()
        .border_1()
        .border_color(p.divider(p.border))
        .border_l_4()
        .border_color(accent)
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap(rems(space::XS))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(rems(space::COMPACT))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(accent)
                                .child(AppIconElement::new(AppIcon::Ui(UiIcon::RUN)).small()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(rems(typography::CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text.muted)
                                .child(rust_i18n::t!("ai.goal_title").to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(rems(typography::BODY))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.foreground)
                                .child(goal.title.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(rems(space::XXS))
                        .child(
                            div()
                                .text_color(accent)
                                .child(AppIconElement::new(AppIcon::Ui(status_icon)).small()),
                        )
                        .child(
                            div()
                                .px(rems(space::COMPACT))
                                .py(rems(space::XXS))
                                .rounded_full()
                                .bg(p.secondary)
                                .text_size(rems(typography::CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(status_label),
                        ),
                ),
        );
    // 目标状态作为独立消息展示：每次状态迁移都渲染一条独立状态行。
    let mut latest_row = h_flex()
        .w_full()
        .items_center()
        .gap(rems(space::XS))
        .px(rems(space::XS))
        .py(rems(space::XS))
        .rounded(p.radius.sm)
        .bg(p.background)
        .child(
            div()
                .flex_shrink_0()
                .text_color(accent)
                .child(AppIconElement::new(AppIcon::Ui(latest_icon)).small()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(rems(typography::CAPTION))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent)
                .child(latest_label),
        );
    if let Some(detail) = latest_detail {
        latest_row = latest_row.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(detail),
        );
    }
    let mut card = card.child(latest_row);

    for (label, value) in [
        (
            rust_i18n::t!("ai.goal_outcome_label").to_string(),
            goal.expected_outcome.as_str(),
        ),
        (
            rust_i18n::t!("ai.goal_constraints_label").to_string(),
            goal.constraints.as_str(),
        ),
        (
            rust_i18n::t!("ai.goal_acceptance_label").to_string(),
            goal.acceptance_criteria.as_str(),
        ),
    ] {
        if let Some(line) = detail_line(label, value, p) {
            card = card.child(line);
        }
    }

    let turns_text = match goal.max_turns {
        Some(limit) => rust_i18n::t!(
            "ai.goal_progress_turns",
            used = goal.turns_used,
            limit = limit
        )
        .to_string(),
        None => {
            rust_i18n::t!("ai.goal_progress_turns_unlimited", used = goal.turns_used).to_string()
        }
    };
    let duration = format_goal_duration(elapsed_ms);
    let duration_text = if let Some(limit) = goal.max_duration_secs {
        format!(
            "{duration} / {}",
            format_goal_duration(limit.saturating_mul(1000))
        )
    } else {
        duration
    };
    let duration_key = if goal.max_duration_secs.is_some() {
        "ai.goal_progress_duration"
    } else {
        "ai.goal_progress_duration_unlimited"
    };
    card = card.child(
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(rems(space::SM))
            .text_size(rems(typography::CAPTION))
            .text_color(p.text.muted)
            .child(div().child(turns_text))
            .child(div().child(rust_i18n::t!(duration_key, duration = duration_text).to_string())),
    );

    if !goal.links.is_empty() {
        let mut links = h_flex()
            .w_full()
            .flex_wrap()
            .gap(rems(space::XS))
            .items_center();
        for link in &goal.links {
            links = links.child(
                h_flex()
                    .items_center()
                    .gap(rems(space::XXS))
                    .px(rems(space::COMPACT))
                    .py(rems(space::XXS))
                    .rounded_full()
                    .bg(p.secondary)
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.text.muted)
                            .child(format!("{}:", link_kind_label(link.kind))),
                    )
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.foreground)
                            .child(link.title.clone()),
                    ),
            );
        }
        card = card.child(links);
    }

    if let Some(summary) = &goal.summary {
        card = card.child(
            v_flex()
                .w_full()
                .gap(rems(space::XXS))
                .p(rems(space::XS))
                .rounded(p.radius.sm)
                .bg(p.secondary)
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.foreground)
                        .child(rust_i18n::t!("ai.goal_summary_title").to_string()),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(summary.text.clone()),
                ),
        );
    }

    let mut actions = h_flex()
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(rems(space::XS));
    match goal.status {
        AiGoalStatus::Active => {
            actions = actions
                .child(action_button(
                    "ai-goal-pause",
                    rust_i18n::t!("ai.goal_action_pause").to_string(),
                    GoalCardAction::Pause,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-complete",
                    rust_i18n::t!("ai.goal_action_complete").to_string(),
                    GoalCardAction::Complete,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-stop",
                    rust_i18n::t!("ai.goal_action_stop").to_string(),
                    GoalCardAction::Stop,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-edit",
                    rust_i18n::t!("ai.goal_action_edit").to_string(),
                    GoalCardAction::Edit,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-clear",
                    rust_i18n::t!("ai.goal_action_clear").to_string(),
                    GoalCardAction::Clear,
                    &on_action,
                ));
        }
        AiGoalStatus::Paused => {
            actions = actions
                .child(action_button(
                    "ai-goal-resume",
                    rust_i18n::t!("ai.goal_action_resume").to_string(),
                    GoalCardAction::Resume,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-complete",
                    rust_i18n::t!("ai.goal_action_complete").to_string(),
                    GoalCardAction::Complete,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-stop",
                    rust_i18n::t!("ai.goal_action_stop").to_string(),
                    GoalCardAction::Stop,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-edit",
                    rust_i18n::t!("ai.goal_action_edit").to_string(),
                    GoalCardAction::Edit,
                    &on_action,
                ))
                .child(action_button(
                    "ai-goal-clear",
                    rust_i18n::t!("ai.goal_action_clear").to_string(),
                    GoalCardAction::Clear,
                    &on_action,
                ));
        }
        AiGoalStatus::Completed | AiGoalStatus::Stopped => {
            actions = actions.child(action_button(
                "ai-goal-clear",
                rust_i18n::t!("ai.goal_action_clear").to_string(),
                GoalCardAction::Clear,
                &on_action,
            ));
        }
    }
    card = card.child(actions);
    card.into_any_element()
}
