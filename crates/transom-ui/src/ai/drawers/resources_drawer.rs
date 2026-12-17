//! 资源与权限诊断抽屉：会话白名单、授权缓存管理、统一资源诊断与详情读取。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::*;
use transom_core::{
    AiApprovalGrantDto, AiConversationResourceScope, AiPanelCapability, AiResourceDiagnostic,
    AiResourceKind,
};

use super::resources_rows::{render_detail_panel, render_diagnostic_row};
use crate::app::ai::view::AiAssistantView;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 添加 MCP Server 表单状态。
pub(in crate::app::ai) struct ResourceFormState {
    pub(in crate::app::ai) id_input: Entity<InputState>,
    pub(in crate::app::ai) name_input: Entity<InputState>,
    pub(in crate::app::ai) command_input: Entity<InputState>,
    pub(in crate::app::ai) args_input: Entity<InputState>,
}

impl ResourceFormState {
    /// 创建 MCP Server 表单输入框。
    pub(in crate::app::ai) fn new(window: &mut Window, cx: &mut Context<AiAssistantView>) -> Self {
        let mut make = |placeholder: String, cx: &mut Context<'_, AiAssistantView>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        Self {
            id_input: make(rust_i18n::t!("ai.resources_mcp_id").to_string(), cx),
            name_input: make(rust_i18n::t!("ai.resources_mcp_name").to_string(), cx),
            command_input: make(rust_i18n::t!("ai.resources_mcp_command").to_string(), cx),
            args_input: make(rust_i18n::t!("ai.resources_mcp_args").to_string(), cx),
        }
    }
}

impl AiAssistantView {
    /// 渲染资源与权限诊断抽屉。
    pub(in crate::app::ai) fn render_resources_body(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_conversation = self.state.conversation.active_conversation_id.is_some();
        let scope = &self.state.conversation.resource_scope;
        let diagnostics = &self.state.conversation.resource_diagnostics;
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
                    .child(rust_i18n::t!("ai.resources_title").to_string()),
            )
            .child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.resources_hint").to_string()),
            );
        if !has_conversation {
            container = container.child(warning_note(
                rust_i18n::t!("ai.resources_no_conversation").to_string(),
                p,
            ));
        }
        container =
            container.child(self.render_scope_section(scope, diagnostics, has_conversation, p, cx));
        container = container.child(self.render_approval_section(p, cx));
        container = container.child(self.render_add_mcp_section(p, cx));
        if let Some(detail) = &self.state.conversation.resource_detail {
            container = container.child(render_detail_panel(detail, p, cx));
        }
        container.into_any_element()
    }

    fn render_scope_section(
        &self,
        scope: &AiConversationResourceScope,
        diagnostics: &[AiResourceDiagnostic],
        has_conversation: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view_reset = cx.entity();
        let mut card = section_shell(
            rust_i18n::t!("ai.resources_scope_title").to_string(),
            Some(
                Button::new("ai-resources-reset-scope")
                    .ghost()
                    .xsmall()
                    .label(rust_i18n::t!("ai.resources_reset_scope").to_string())
                    .on_click(move |_, _, cx| {
                        view_reset.update(cx, |this, cx| this.reset_resource_scope(cx));
                    })
                    .into_any_element(),
            ),
            p,
        );
        for (kind, title_key) in [
            (AiResourceKind::Skill, "ai.resources_skills"),
            (AiResourceKind::Tool, "ai.resources_tools"),
            (AiResourceKind::McpServer, "ai.resources_mcp"),
            (AiResourceKind::AcpAgent, "ai.resources_acp"),
        ] {
            let rows: Vec<&AiResourceDiagnostic> = diagnostics
                .iter()
                .filter(|item| item.kind == kind)
                .collect();
            if rows.is_empty() {
                continue;
            }
            card = card.child(group_heading(rust_i18n::t!(title_key).to_string(), p));
            for item in rows {
                let allowed = diagnostic_allowed(scope, item);
                card = card.child(render_diagnostic_row(
                    cx.entity(),
                    item,
                    allowed,
                    has_conversation,
                    p,
                ));
            }
        }
        card = card.child(group_heading(
            rust_i18n::t!("ai.resources_capabilities").to_string(),
            p,
        ));
        for capability in AiPanelCapability::ALL {
            let allowed = scope.allows_capability(*capability);
            let view = cx.entity();
            let cap = *capability;
            card = card.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(rems(space::XS))
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.foreground)
                            .child(cap.as_str()),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "ai-resource-cap-{}",
                            cap.as_str()
                        )))
                        .ghost()
                        .xsmall()
                        .label(if allowed {
                            rust_i18n::t!("ai.resources_session_allowed").to_string()
                        } else {
                            rust_i18n::t!("ai.resources_session_denied").to_string()
                        })
                        .on_click(move |_, _, cx| {
                            if has_conversation {
                                view.update(cx, |this, cx| {
                                    this.toggle_session_capability(cap, cx);
                                });
                            }
                        }),
                    ),
            );
        }
        card.into_any_element()
    }

    fn render_approval_section(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let grants = &self.state.conversation.approval_grants;
        let clear = (!grants.is_empty()).then(|| {
            let view = cx.entity();
            Button::new("ai-grants-clear")
                .ghost()
                .xsmall()
                .label(rust_i18n::t!("ai.resources_grants_clear").to_string())
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.clear_approval_grants(cx));
                })
                .into_any_element()
        });
        let mut card = section_shell(
            rust_i18n::t!("ai.resources_approvals").to_string(),
            clear,
            p,
        );
        if grants.is_empty() {
            card = card.child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.resources_approvals_empty").to_string()),
            );
            return card.into_any_element();
        }
        for (index, grant) in grants.iter().enumerate() {
            let view = cx.entity();
            let grant_clone = grant.clone();
            card = card.child(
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
                                    .font_family("monospace")
                                    .text_size(rems(typography::CAPTION))
                                    .text_color(p.foreground)
                                    .child(grant.prefix.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(rems(typography::CAPTION))
                                    .text_color(p.text.muted)
                                    .child(grant_scope_label(grant)),
                            ),
                    )
                    .child(
                        Button::new(("ai-grant-revoke", index))
                            .ghost()
                            .xsmall()
                            .label(rust_i18n::t!("ai.resources_grant_revoke").to_string())
                            .on_click(move |_, _, cx| {
                                let grant = grant_clone.clone();
                                view.update(cx, |this, cx| this.revoke_approval_grant(grant, cx));
                            }),
                    ),
            );
        }
        card.into_any_element()
    }

    fn render_add_mcp_section(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let form = &self.resource_form;
        let view = cx.entity();
        let mut card = section_shell(rust_i18n::t!("ai.resources_add_mcp").to_string(), None, p);
        card = card
            .child(form_field(
                rust_i18n::t!("ai.resources_mcp_id").to_string(),
                &form.id_input,
                p,
            ))
            .child(form_field(
                rust_i18n::t!("ai.resources_mcp_name").to_string(),
                &form.name_input,
                p,
            ))
            .child(form_field(
                rust_i18n::t!("ai.resources_mcp_command").to_string(),
                &form.command_input,
                p,
            ))
            .child(form_field(
                rust_i18n::t!("ai.resources_mcp_args").to_string(),
                &form.args_input,
                p,
            ))
            .child(
                h_flex().w_full().justify_end().child(
                    Button::new("ai-mcp-add")
                        .primary()
                        .xsmall()
                        .label(rust_i18n::t!("ai.resources_add_mcp").to_string())
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| {
                                this.add_mcp_server_from_form(window, cx);
                            });
                        }),
                ),
            );
        if let Some((agent_id, running, detail)) = &self.state.config.acp_install_status {
            card = card.child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(format!(
                        "{agent_id} · {} · {detail}",
                        if *running {
                            rust_i18n::t!("ai.resources_install").to_string()
                        } else {
                            rust_i18n::t!("ai.resources_detail_title").to_string()
                        }
                    )),
            );
        }
        card.into_any_element()
    }
}

fn diagnostic_allowed(scope: &AiConversationResourceScope, item: &AiResourceDiagnostic) -> bool {
    match item.kind {
        AiResourceKind::Skill => scope.allowed_skills.as_ref().is_none_or(|list| {
            list.iter().any(|allowed| {
                allowed
                    .trim()
                    .trim_start_matches('/')
                    .eq_ignore_ascii_case(item.id.trim_start_matches('/'))
            })
        }),
        AiResourceKind::Tool => scope.allows_tool(&item.id),
        AiResourceKind::McpServer => scope.allows_mcp(&item.id),
        AiResourceKind::AcpAgent => item.enabled,
    }
}

pub(super) fn section_shell(title: String, right: Option<AnyElement>, p: &Palette) -> Div {
    let mut card = v_flex()
        .w_full()
        .p(rems(space::SM))
        .gap(rems(space::XS))
        .rounded(p.radius.md)
        .bg(p.surface.floating)
        .border_1()
        .border_color(p.divider(p.border));
    let mut header = h_flex().w_full().justify_between().items_center().child(
        div()
            .text_size(rems(typography::BODY))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.foreground)
            .child(title),
    );
    if let Some(control) = right {
        header = header.child(control);
    }
    card = card.child(header);
    card
}

fn group_heading(title: String, p: &Palette) -> AnyElement {
    div()
        .pt(rems(space::XXS))
        .text_size(rems(typography::CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text.muted)
        .child(title)
        .into_any_element()
}

pub(super) fn status_pill(text: String, color: gpui_kit::Hsla, p: &Palette) -> AnyElement {
    div()
        .px(rems(space::COMPACT))
        .py(rems(space::XXS))
        .rounded_full()
        .bg(p.secondary)
        .text_size(rems(typography::CAPTION))
        .text_color(color)
        .child(text)
        .into_any_element()
}

fn warning_note(text: String, p: &Palette) -> AnyElement {
    div()
        .w_full()
        .p(rems(space::XS))
        .rounded(p.radius.sm)
        .bg(p.secondary)
        .text_size(rems(typography::CAPTION))
        .text_color(p.warning)
        .child(text)
        .into_any_element()
}

fn grant_scope_label(grant: &AiApprovalGrantDto) -> String {
    let host = grant.host_id.as_deref().unwrap_or("-");
    format!("{} · {} · {:?}", grant.namespace, host, grant.protection)
}

fn form_field(label: String, input: &Entity<InputState>, p: &Palette) -> AnyElement {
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
        .into_any_element()
}
