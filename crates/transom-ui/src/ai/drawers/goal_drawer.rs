//! AI 会话长期目标编辑抽屉：创建/编辑目标、预算限制与关联运维目标/任务单。

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::*;
use transom_core::{AiGoal, AiGoalLinkKind};

use super::super::cards::goal_card::GoalCardAction;
use super::super::view::AiAssistantView;

pub(in crate::app::ai) use super::goal_form::GoalFormState;

use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 目标抽屉无参数窗口回调类型。
pub(in crate::app::ai) type GoalWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
/// 目标抽屉解除关联回调类型。
pub(in crate::app::ai) type GoalUnlinkAction = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// 目标抽屉交互回调。
pub(in crate::app::ai) struct GoalDrawerActions {
    pub(in crate::app::ai) on_save: GoalWindowAction,
    pub(in crate::app::ai) on_link_ticket: GoalWindowAction,
    pub(in crate::app::ai) on_link_operation: GoalWindowAction,
    pub(in crate::app::ai) on_unlink: GoalUnlinkAction,
}

/// 目标抽屉渲染参数。
pub(in crate::app::ai) struct GoalDrawerParams<'a> {
    pub(in crate::app::ai) has_conversation: bool,
    pub(in crate::app::ai) goal: Option<&'a AiGoal>,
    pub(in crate::app::ai) form: &'a GoalFormState,
    pub(in crate::app::ai) p: &'a Palette,
}

fn field(label: String, input: &Entity<InputState>, p: &Palette) -> Div {
    v_flex()
        .w_full()
        .gap(rems(space::XXS))
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(label),
        )
        .child(Input::new(input).small())
}

fn link_kind_label(kind: AiGoalLinkKind) -> String {
    match kind {
        AiGoalLinkKind::OperationGoal => rust_i18n::t!("ai.goal_kind_operation").to_string(),
        AiGoalLinkKind::TaskTicket => rust_i18n::t!("ai.goal_kind_ticket").to_string(),
    }
}

/// 渲染会话长期目标抽屉。
pub(in crate::app::ai) fn render_goal_drawer(
    params: GoalDrawerParams<'_>,
    actions: GoalDrawerActions,
) -> AnyElement {
    let GoalDrawerParams {
        has_conversation,
        goal,
        form,
        p,
    } = params;
    let heading = if goal.is_some() {
        rust_i18n::t!("ai.goal_drawer_edit").to_string()
    } else {
        rust_i18n::t!("ai.goal_drawer_create").to_string()
    };
    let mut container = v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .p(rems(space::SM))
        .gap(rems(space::SM))
        .overflow_y_scrollbar()
        .child(
            div()
                .text_size(rems(typography::BODY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.foreground)
                .child(heading),
        )
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(rust_i18n::t!("ai.goal_drawer_hint").to_string()),
        );
    if !has_conversation {
        return container
            .child(
                div()
                    .w_full()
                    .p(rems(space::SM))
                    .rounded(p.radius.md)
                    .bg(p.surface.floating)
                    .border_1()
                    .border_color(p.divider(p.border))
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.warning)
                    .child(rust_i18n::t!("ai.goal_no_conversation").to_string()),
            )
            .into_any_element();
    }

    container = container
        .child(field(
            rust_i18n::t!("ai.goal_title_label").to_string(),
            &form.title_input,
            p,
        ))
        .child(field(
            rust_i18n::t!("ai.goal_outcome_label").to_string(),
            &form.outcome_input,
            p,
        ))
        .child(field(
            rust_i18n::t!("ai.goal_constraints_label").to_string(),
            &form.constraints_input,
            p,
        ))
        .child(field(
            rust_i18n::t!("ai.goal_acceptance_label").to_string(),
            &form.criteria_input,
            p,
        ))
        .child(
            h_flex()
                .w_full()
                .gap(rems(space::SM))
                .items_start()
                .child(
                    field(
                        rust_i18n::t!("ai.goal_max_turns_label").to_string(),
                        &form.max_turns_input,
                        p,
                    )
                    .flex_1(),
                )
                .child(
                    field(
                        rust_i18n::t!("ai.goal_max_duration_label").to_string(),
                        &form.max_duration_input,
                        p,
                    )
                    .flex_1(),
                ),
        );

    let on_save = actions.on_save.clone();
    container = container.child(
        h_flex().w_full().justify_end().child(
            Button::new("ai-goal-save")
                .primary()
                .small()
                .label(rust_i18n::t!("ai.goal_save").to_string())
                .on_click(move |_, window, cx| on_save(window, cx)),
        ),
    );

    if let Some(goal) = goal {
        if goal.status.is_terminal() {
            if let Some(summary) = &goal.summary {
                container = container.child(
                    v_flex()
                        .w_full()
                        .gap(rems(space::XXS))
                        .p(rems(space::SM))
                        .rounded(p.radius.md)
                        .bg(p.surface.floating)
                        .border_1()
                        .border_color(p.divider(p.border))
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
        } else {
            let mut links_card = v_flex()
                .w_full()
                .gap(rems(space::XS))
                .p(rems(space::SM))
                .rounded(p.radius.md)
                .bg(p.surface.floating)
                .border_1()
                .border_color(p.divider(p.border))
                .child(
                    div()
                        .text_size(rems(typography::BODY))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.foreground)
                        .child(rust_i18n::t!("ai.goal_links_title").to_string()),
                );
            if goal.links.is_empty() {
                links_card = links_card.child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.goal_links_empty").to_string()),
                );
            } else {
                for (index, link) in goal.links.iter().enumerate() {
                    let id = link.id.clone();
                    let on_unlink = actions.on_unlink.clone();
                    links_card = links_card.child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(rems(space::XS))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(rems(space::XS))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .px(rems(space::COMPACT))
                                            .py(rems(space::XXS))
                                            .rounded_full()
                                            .bg(p.secondary)
                                            .text_size(rems(typography::CAPTION))
                                            .text_color(p.text.muted)
                                            .child(link_kind_label(link.kind)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(rems(typography::CAPTION))
                                            .text_color(p.foreground)
                                            .child(format!("{} ({})", link.title, link.id)),
                                    ),
                            )
                            .child(
                                Button::new(("ai-goal-unlink", index))
                                    .ghost()
                                    .xsmall()
                                    .label(rust_i18n::t!("ai.goal_unlink").to_string())
                                    .on_click(move |_, window, cx| {
                                        on_unlink(id.clone(), window, cx)
                                    }),
                            ),
                    );
                }
            }
            let on_ticket = actions.on_link_ticket.clone();
            let on_operation = actions.on_link_operation.clone();
            links_card = links_card
                .child(field(
                    rust_i18n::t!("ai.goal_link_id_placeholder").to_string(),
                    &form.link_id_input,
                    p,
                ))
                .child(field(
                    rust_i18n::t!("ai.goal_link_title_placeholder").to_string(),
                    &form.link_title_input,
                    p,
                ))
                .child(
                    h_flex()
                        .w_full()
                        .gap(rems(space::XS))
                        .justify_end()
                        .child(
                            Button::new("ai-goal-link-ticket")
                                .ghost()
                                .xsmall()
                                .label(rust_i18n::t!("ai.goal_link_ticket").to_string())
                                .on_click(move |_, window, cx| on_ticket(window, cx)),
                        )
                        .child(
                            Button::new("ai-goal-link-operation")
                                .ghost()
                                .xsmall()
                                .label(rust_i18n::t!("ai.goal_link_operation").to_string())
                                .on_click(move |_, window, cx| on_operation(window, cx)),
                        ),
                );
            container = container.child(links_card);
        }
    }
    container.into_any_element()
}

impl AiAssistantView {
    /// 渲染会话长期目标编辑抽屉。
    pub(in crate::app::ai) fn render_goal_body(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_conversation = self.state.conversation.active_conversation_id.is_some();
        let goal = self.state.active_goal().cloned();
        let view_save = cx.entity();
        let view_ticket = cx.entity();
        let view_operation = cx.entity();
        let view_unlink = cx.entity();
        render_goal_drawer(
            GoalDrawerParams {
                has_conversation,
                goal: goal.as_ref(),
                form: &self.goal_form,
                p,
            },
            GoalDrawerActions {
                on_save: Rc::new(move |window, cx| {
                    view_save.update(cx, |this, cx| this.save_goal_from_drawer(window, cx));
                }),
                on_link_ticket: Rc::new(move |window, cx| {
                    view_ticket.update(cx, |this, cx| {
                        this.link_goal_item(AiGoalLinkKind::TaskTicket, window, cx);
                    });
                }),
                on_link_operation: Rc::new(move |window, cx| {
                    view_operation.update(cx, |this, cx| {
                        this.link_goal_item(AiGoalLinkKind::OperationGoal, window, cx);
                    });
                }),
                on_unlink: Rc::new(move |id, window, cx| {
                    view_unlink.update(cx, |this, cx| {
                        this.handle_goal_action(GoalCardAction::Unlink(id), window, cx);
                    });
                }),
            },
        )
    }
}
