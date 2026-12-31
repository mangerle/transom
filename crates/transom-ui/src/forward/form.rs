//! 转发面板的新增/编辑表单与预设按钮。

use super::form_fields::{
    forward_endpoint_titles, render_disabled_field, render_editing_badge, render_endpoint_group,
    render_flow_banner, render_forward_divider, render_forward_error,
};
use super::{ForwardKindChoice, ForwardView};
use crate::divider::{DividerEdge, DividerStyled};
use crate::palette::Palette;
use gpui_kit::base::{Selectable, h_flex, v_flex};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants};
use gpui_kit::component::input::Input;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

impl ForwardView {
    /// 应用一条端口转发预设，只填充空名称与端口字段。
    fn apply_preset(
        &mut self,
        preset: &'static transom_core::ForwardPreset,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.kind = match preset.kind {
            transom_core::ForwardPresetKind::Local => ForwardKindChoice::Local,
            transom_core::ForwardPresetKind::Dynamic => ForwardKindChoice::Dynamic,
        };
        if self.state.name_input.read(cx).value().trim().is_empty() {
            self.state.name_input.update(cx, |input, cx| {
                input.set_value(label.to_string(), window, cx);
            });
        }
        self.state.bind_port_input.update(cx, |input, cx| {
            input.set_value(preset.listen_port.to_string(), window, cx);
        });
        if preset.needs_target() {
            self.state.target_port_input.update(cx, |input, cx| {
                input.set_value(preset.target_port.to_string(), window, cx);
            });
        }
        cx.notify();
    }

    /// 转发类型三选一：本地 / 远程 / 动态。
    pub(crate) fn render_kind_selector(
        &self,
        kind: ForwardKindChoice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        ButtonGroup::new("forward-kind")
            .small()
            .child(
                Button::new("forward-mode-local")
                    .small()
                    .label(rust_i18n::t!("forward.local").to_string())
                    .selected(kind == ForwardKindChoice::Local),
            )
            .child(
                Button::new("forward-mode-remote")
                    .small()
                    .label(rust_i18n::t!("forward.remote").to_string())
                    .selected(kind == ForwardKindChoice::Remote),
            )
            .child(
                Button::new("forward-mode-dynamic")
                    .small()
                    .label(rust_i18n::t!("forward.dynamic").to_string())
                    .selected(kind == ForwardKindChoice::Dynamic),
            )
            .on_click(cx.listener(|this, clicks: &Vec<usize>, _, cx| {
                let kind = match clicks.first() {
                    Some(0) => Some(ForwardKindChoice::Local),
                    Some(1) => Some(ForwardKindChoice::Remote),
                    Some(2) => Some(ForwardKindChoice::Dynamic),
                    _ => None,
                };
                if let Some(kind) = kind {
                    this.state.kind = kind;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    /// 端口转发规则表单渲染：支持顶部折叠箭头收起，编辑态自动展开并复用同一份草稿。
    pub(crate) fn render_forward_add_form(
        &self,
        tab_id: transom_core::TabId,
        cx: &mut Context<Self>,
        p: &Palette,
    ) -> AnyElement {
        let kind = self.state.kind;
        let editing = self.state.editing_id.is_some();
        let expanded = self.state.form_expanded || editing;
        let header = render_form_toggle_header(tab_id, editing, expanded, cx, p);

        let mut container = v_flex()
            .w_full()
            .flex_none()
            .border_color(p.divider(p.sidebar_border))
            .divider_edge(DividerEdge::Top, p.divider_width)
            .child(header);

        if !expanded {
            return container.into_any_element();
        }

        let panel_error = self.state.error.clone();
        let name_input = self.state.name_input.clone();
        let bind_host_input = self.state.bind_host_input.clone();
        let bind_port_input = self.state.bind_port_input.clone();
        let target_host_input = self.state.target_host_input.clone();
        let target_port_input = self.state.target_port_input.clone();

        let kind_buttons = self.render_kind_selector(kind, cx);
        let preset_buttons = render_forward_presets(cx, p);
        let flow_banner = render_flow_banner(kind, p);

        let mut add_form = v_flex()
            .id(ElementId::Name(
                format!("forward-form-body-{tab_id}").into(),
            ))
            .w_full()
            .max_h(px(460.0))
            .overflow_y_scroll()
            .px_2p5()
            .pb_3()
            .pt_1()
            .gap_2p5();

        if editing {
            add_form = add_form.child(render_editing_badge(p));
        }

        add_form = add_form
            .child(kind_buttons)
            .child(flow_banner)
            .child(preset_buttons)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.foreground)
                            .child(rust_i18n::t!("forward.rule_name_optional").to_string()),
                    )
                    .child(Input::new(&name_input).w_full()),
            );

        let (listen_title, target_title) = forward_endpoint_titles(kind);
        add_form = add_form.child(render_endpoint_group(
            listen_title,
            rust_i18n::t!("forward.bind_host").to_string(),
            Input::new(&bind_host_input).w_full().into_any_element(),
            rust_i18n::t!("forward.bind_port").to_string(),
            Input::new(&bind_port_input).w_full().into_any_element(),
            p,
        ));

        let (target_title_text, target_host_el, target_port_el) = if kind
            == ForwardKindChoice::Dynamic
        {
            (
                rust_i18n::t!("forward.target_dynamic_title").to_string(),
                render_disabled_field(rust_i18n::t!("forward.target_dynamic_hint").to_string(), p),
                render_disabled_field(rust_i18n::t!("forward.target_dynamic_port").to_string(), p),
            )
        } else {
            (
                target_title,
                Input::new(&target_host_input).w_full().into_any_element(),
                Input::new(&target_port_input).w_full().into_any_element(),
            )
        };

        add_form = add_form
            .child(render_forward_divider(p))
            .child(render_endpoint_group(
                target_title_text,
                rust_i18n::t!("forward.target_host").to_string(),
                target_host_el,
                rust_i18n::t!("forward.target_port").to_string(),
                target_port_el,
                p,
            ))
            .child(render_forward_actions(tab_id, editing, cx));

        if let Some(error) = panel_error {
            add_form = add_form.child(render_forward_error(error, p));
        }

        container = container.child(add_form);
        container.into_any_element()
    }
}

fn render_form_toggle_header(
    tab_id: transom_core::TabId,
    editing: bool,
    expanded: bool,
    cx: &mut Context<ForwardView>,
    p: &Palette,
) -> AnyElement {
    let toggle_label = if editing {
        rust_i18n::t!("forward.editing_badge").to_string()
    } else {
        rust_i18n::t!("forward.add").to_string()
    };
    let chevron = if expanded {
        AppIcon::Ui(UiIcon::CHEVRON_DOWN)
    } else {
        AppIcon::Ui(UiIcon::CHEVRON_UP)
    };
    let accent_icon = if editing {
        AppIcon::Ui(UiIcon::EDIT)
    } else {
        AppIcon::Ui(UiIcon::ADD)
    };
    h_flex()
        .id(ElementId::Name(
            format!("forward-form-toggle-{tab_id}").into(),
        ))
        .w_full()
        .px_2p5()
        .py_2()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .hover(|style| style.bg(p.surface.hover))
        .on_click(cx.listener(|view, _, _, cx| {
            view.toggle_form_expanded(cx);
        }))
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(
                    AppIconElement::new(accent_icon)
                        .xsmall()
                        .text_color(if editing {
                            p.warning
                        } else {
                            p.muted_foreground
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if editing { p.warning } else { p.foreground })
                        .child(toggle_label),
                ),
        )
        .child(
            AppIconElement::new(chevron)
                .small()
                .text_color(p.muted_foreground),
        )
        .into_any_element()
}

fn render_forward_presets(cx: &mut Context<ForwardView>, p: &Palette) -> AnyElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.muted_foreground)
                .child(rust_i18n::t!("forward.preset_header").to_string()),
        )
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .children(transom_core::FORWARD_PRESETS.iter().map(|preset| {
                    let preset_label = rust_i18n::t!(preset.label_key).to_string();
                    let label_for_click = preset_label.clone();
                    div()
                        .id(ElementId::Name(
                            format!("forward-preset-{}", preset.listen_port).into(),
                        ))
                        .px_2()
                        .py_0p5()
                        .rounded(p.radius.sm)
                        .bg(p.surface.ghost)
                        .border_1()
                        .border_color(p.stroke.subtle)
                        .text_xs()
                        .cursor_pointer()
                        .hover(|style| style.bg(p.surface.hover).border_color(p.primary))
                        .child(preset_label)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.apply_preset(preset, &label_for_click, window, cx);
                        }))
                })),
        )
        .into_any_element()
}

fn render_forward_actions(
    tab_id: transom_core::TabId,
    editing: bool,
    cx: &mut Context<ForwardView>,
) -> AnyElement {
    if editing {
        h_flex()
            .gap_2()
            .w_full()
            .child(
                div().flex_1().child(
                    Button::new("forward-save-edit")
                        .primary()
                        .small()
                        .w_full()
                        .child(
                            h_flex()
                                .items_center()
                                .justify_center()
                                .gap_1p5()
                                .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHECK)).xsmall())
                                .child(rust_i18n::t!("forward.save_edit").to_string()),
                        )
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if let Some(rule) = view.build_rule(cx) {
                                cx.emit(super::ForwardPanelEvent::UpdateRule { tab_id, rule });
                                view.cancel_edit(window, cx);
                                cx.notify();
                            }
                        })),
                ),
            )
            .child(div().flex_1().child(crate::widgets::dialog_cancel_button(
                "forward-cancel-edit",
                rust_i18n::t!("common.cancel").to_string(),
                cx.listener(move |view, _, window, cx| {
                    view.cancel_edit(window, cx);
                }),
            )))
            .into_any_element()
    } else {
        h_flex()
            .w_full()
            .child(
                Button::new("forward-add")
                    .primary()
                    .small()
                    .w_full()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .child(AppIconElement::new(AppIcon::Ui(UiIcon::ADD)).xsmall())
                            .child(rust_i18n::t!("forward.add").to_string()),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(rule) = view.build_rule(cx) {
                            cx.emit(super::ForwardPanelEvent::SubmitRule { tab_id, rule });
                            cx.notify();
                        }
                    })),
            )
            .into_any_element()
    }
}
