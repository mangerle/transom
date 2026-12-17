//! 资源诊断单行与详情面板渲染子组件。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::*;
use transom_core::{AiResourceDiagnostic, AiResourceKind};
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use super::resources_drawer::{section_shell, status_pill};
use crate::app::ai::view::AiAssistantView;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

pub(super) fn render_diagnostic_row(
    view: Entity<AiAssistantView>,
    item: &AiResourceDiagnostic,
    allowed: bool,
    has_conversation: bool,
    p: &Palette,
) -> AnyElement {
    let kind = item.kind;
    let id = item.id.clone();
    let name = item.name.clone();
    let install_command = item.install_command.clone();
    let mut row = v_flex()
        .w_full()
        .gap(rems(space::XXS))
        .px(rems(space::XS))
        .py(rems(space::XS))
        .rounded(p.radius.sm)
        .bg(p.background)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(rems(space::XS))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(rems(space::XXS))
                        .child(
                            div()
                                .truncate()
                                .text_size(rems(typography::CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.foreground)
                                .child(if name == id {
                                    id.clone()
                                } else {
                                    format!("{name} ({id})")
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.text.muted)
                                .child(item.detail.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(rems(space::XXS))
                        .items_center()
                        .child(status_pill(
                            if item.enabled {
                                rust_i18n::t!("ai.resources_enable").to_string()
                            } else {
                                rust_i18n::t!("ai.resources_disable").to_string()
                            },
                            if item.enabled {
                                p.success
                            } else {
                                p.text.muted
                            },
                            p,
                        ))
                        .child(status_pill(
                            if item.available {
                                rust_i18n::t!("ai.resources_session_allowed").to_string()
                            } else {
                                rust_i18n::t!("ai.resources_degraded").to_string()
                            },
                            if item.available { p.primary } else { p.warning },
                            p,
                        )),
                ),
        );
    let mut actions = h_flex()
        .w_full()
        .flex_wrap()
        .justify_end()
        .gap(rems(space::XS));
    if matches!(
        kind,
        AiResourceKind::Skill | AiResourceKind::Tool | AiResourceKind::McpServer
    ) {
        let click_view = view.clone();
        let click_id = id.clone();
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-resource-session-{id}")))
                .ghost()
                .xsmall()
                .label(if allowed {
                    rust_i18n::t!("ai.resources_session_allowed").to_string()
                } else {
                    rust_i18n::t!("ai.resources_session_denied").to_string()
                })
                .on_click(move |_, _, cx| {
                    if !has_conversation {
                        return;
                    }
                    let id = click_id.clone();
                    click_view.update(cx, |this, cx| match kind {
                        AiResourceKind::Skill => this.toggle_session_skill(&id, cx),
                        AiResourceKind::Tool => this.toggle_session_tool(&id, cx),
                        AiResourceKind::McpServer => this.toggle_session_mcp(&id, cx),
                        AiResourceKind::AcpAgent => {}
                    });
                }),
        );
    }
    let read_view = view.clone();
    let read_id = id.clone();
    actions = actions.child(
        Button::new(SharedString::from(format!("ai-resource-read-{id}")))
            .ghost()
            .xsmall()
            .accessibility_label(rust_i18n::t!("ai.resources_read").to_string())
            .tooltip(rust_i18n::t!("ai.resources_read").to_string())
            .child(AppIconElement::new(AppIcon::Ui(UiIcon::SHOW)).small())
            .on_click(move |_, _, cx| {
                let id = read_id.clone();
                read_view.update(cx, |this, cx| this.read_resource_detail(kind, &id, cx));
            }),
    );
    let builtin_mcp = kind == AiResourceKind::McpServer && id == "transom";
    if kind != AiResourceKind::Tool && !builtin_mcp {
        let toggle_view = view.clone();
        let toggle_id = id.clone();
        let enable = !item.enabled;
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-resource-toggle-{id}")))
                .ghost()
                .xsmall()
                .label(if enable {
                    rust_i18n::t!("ai.resources_enable").to_string()
                } else {
                    rust_i18n::t!("ai.resources_disable").to_string()
                })
                .on_click(move |_, _, cx| {
                    let id = toggle_id.clone();
                    toggle_view.update(cx, |this, cx| {
                        this.toggle_resource_enabled(kind, &id, enable, cx);
                    });
                }),
        );
    }
    if let Some(command) = install_command {
        let install_view = view.clone();
        let install_id = id.clone();
        let install_name = name.clone();
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-resource-install-{id}")))
                .ghost()
                .xsmall()
                .label(rust_i18n::t!("ai.resources_install").to_string())
                .on_click(move |_, _, cx| {
                    let id = install_id.clone();
                    let name = install_name.clone();
                    let command = command.clone();
                    install_view.update(cx, |this, cx| {
                        this.install_acp_resource(&id, &name, &command, cx);
                    });
                }),
        );
    }
    if kind == AiResourceKind::McpServer && !builtin_mcp {
        let remove_view = view;
        let remove_id = id;
        actions = actions.child(
            Button::new(SharedString::from(format!(
                "ai-resource-remove-{remove_id}"
            )))
            .ghost()
            .xsmall()
            .label(rust_i18n::t!("ai.resources_remove").to_string())
            .on_click(move |_, _, cx| {
                let id = remove_id.clone();
                remove_view.update(cx, |this, cx| this.remove_mcp_server(&id, cx));
            }),
        );
    }
    row = row.child(actions);
    row.into_any_element()
}

pub(super) fn render_detail_panel(
    detail: &str,
    p: &Palette,
    cx: &mut Context<AiAssistantView>,
) -> AnyElement {
    let view = cx.entity();
    section_shell(
        rust_i18n::t!("ai.resources_detail_title").to_string(),
        Some(
            Button::new("ai-resource-detail-close")
                .ghost()
                .xsmall()
                .label(rust_i18n::t!("ai.resources_read_close").to_string())
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        this.state.conversation.resource_detail = None;
                        cx.notify();
                    });
                })
                .into_any_element(),
        ),
        p,
    )
    .child(
        div()
            .w_full()
            .max_h(rems(16.0))
            .overflow_y_scrollbar()
            .p(rems(space::XS))
            .rounded(p.radius.sm)
            .bg(p.background)
            .font_family("monospace")
            .text_size(rems(typography::CAPTION))
            .text_color(p.foreground)
            .child(detail.to_owned()),
    )
    .into_any_element()
}
