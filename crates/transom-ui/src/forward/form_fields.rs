//! 端口转发规则表单的展示辅助组件。

use super::ForwardKindChoice;
use crate::palette::Palette;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

pub(super) fn render_flow_banner(kind: ForwardKindChoice, p: &Palette) -> AnyElement {
    let (kind_help_text, flow_text) = match kind {
        ForwardKindChoice::Local => (
            rust_i18n::t!("forward.kind_help_local").to_string(),
            rust_i18n::t!("forward.flow_local").to_string(),
        ),
        ForwardKindChoice::Remote => (
            rust_i18n::t!("forward.kind_help_remote").to_string(),
            rust_i18n::t!("forward.flow_remote").to_string(),
        ),
        ForwardKindChoice::Dynamic => (
            rust_i18n::t!("forward.kind_help_dynamic").to_string(),
            rust_i18n::t!("forward.flow_dynamic").to_string(),
        ),
    };
    v_flex()
        .min_h(px(52.0))
        .p_2()
        .gap_1()
        .rounded(p.radius.sm)
        .bg(p.surface.subtle)
        .border_1()
        .border_color(p.stroke.subtle)
        .child(
            div()
                .text_xs()
                .text_color(p.muted_foreground)
                .line_height(rems(1.2))
                .child(kind_help_text),
        )
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .text_xs()
                .text_color(p.primary)
                .font_weight(FontWeight::MEDIUM)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::LIGHTNING)).xsmall())
                .child(flow_text),
        )
        .into_any_element()
}

pub(super) fn render_editing_badge(p: &Palette) -> AnyElement {
    h_flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_1()
        .rounded(p.radius.sm)
        .bg(p.tone.warning_subtle)
        .border_1()
        .border_color(p.warning.opacity(0.4))
        .child(
            AppIconElement::new(AppIcon::Ui(UiIcon::EDIT))
                .small()
                .text_color(p.warning),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.warning)
                .child(rust_i18n::t!("forward.editing_badge").to_string()),
        )
        .into_any_element()
}

pub(super) fn forward_endpoint_titles(kind: ForwardKindChoice) -> (String, String) {
    match kind {
        ForwardKindChoice::Local => (
            rust_i18n::t!("forward.listen_local_title").to_string(),
            rust_i18n::t!("forward.target_remote_title").to_string(),
        ),
        ForwardKindChoice::Remote => (
            rust_i18n::t!("forward.listen_remote_title").to_string(),
            rust_i18n::t!("forward.target_local_title").to_string(),
        ),
        ForwardKindChoice::Dynamic => (
            rust_i18n::t!("forward.socks5_listen_title").to_string(),
            String::new(),
        ),
    }
}

pub(super) fn render_forward_error(error: String, p: &Palette) -> AnyElement {
    h_flex()
        .p_2()
        .gap_1p5()
        .items_center()
        .rounded(p.radius.sm)
        .bg(p.tone.danger_subtle)
        .border_1()
        .border_color(p.danger.opacity(0.4))
        .child(
            AppIconElement::new(AppIcon::Ui(UiIcon::ERROR))
                .xsmall()
                .text_color(p.danger),
        )
        .child(div().text_xs().text_color(p.danger).child(error))
        .into_any_element()
}

/// 端点字段分组：组标题在顶，地址与端口并排并在各自输入框上方标出名称。
pub(super) fn render_endpoint_group(
    title: String,
    host_label: String,
    host_field: AnyElement,
    port_label: String,
    port_field: AnyElement,
    p: &Palette,
) -> AnyElement {
    v_flex()
        .gap_1()
        .w_full()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.foreground)
                .child(title),
        )
        .child(
            h_flex()
                .w_full()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted_foreground)
                                .child(host_label),
                        )
                        .child(host_field),
                )
                .child(
                    v_flex()
                        .w(px(96.0))
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted_foreground)
                                .child(port_label),
                        )
                        .child(port_field),
                ),
        )
        .into_any_element()
}

/// 置灰占位字段：用于动态 SOCKS5 目标端点，保持表单结构与高度恒定。
pub(super) fn render_disabled_field(placeholder: String, p: &Palette) -> AnyElement {
    h_flex()
        .w_full()
        .h(px(28.0))
        .px_2()
        .rounded(p.radius.sm)
        .bg(p.surface.ghost)
        .border_1()
        .border_color(p.stroke.faint)
        .items_center()
        .child(
            div()
                .text_xs()
                .text_color(p.muted_foreground)
                .child(placeholder),
        )
        .into_any_element()
}

/// 监听到目标之间的分隔线。
pub(super) fn render_forward_divider(p: &Palette) -> AnyElement {
    h_flex()
        .py_0p5()
        .items_center()
        .gap_2()
        .child(div().flex_1().h(px(1.0)).bg(p.stroke.faint))
        .child(
            h_flex()
                .gap_1()
                .items_center()
                .text_xs()
                .text_color(p.muted_foreground)
                .child(
                    AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_DOWN))
                        .xsmall()
                        .text_color(p.muted_foreground),
                )
                .child(rust_i18n::t!("forward.forward_to").to_string()),
        )
        .child(div().flex_1().h(px(1.0)).bg(p.stroke.faint))
        .into_any_element()
}
