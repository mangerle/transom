//! AI 目标会话选择器弹层的行级子组件渲染（作用域模式行、已连接会话行、@提及目标行）。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::*;
use transom_core::{SessionId, TabId};
use transom_ui_icons::{AppIcon, AppIconElement, CustomIcon, DomainIcon, UiIcon};

use crate::app::ai::mention_menu::{AiMentionCandidate, AiMentionKind};
use crate::app::ai::state::ActiveAiSessionInfo;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 渲染「协同」切换按钮。
pub(super) fn render_coop_toggle_btn(
    id: impl Into<ElementId>,
    selected: bool,
    p: &Palette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let coop_label = rust_i18n::t!("ai.target_coop_btn").to_string();
    let mut btn = h_flex()
        .id(id)
        .px(px(6.0))
        .py(px(2.0))
        .rounded(p.radius.sm)
        .border_1()
        .cursor_pointer()
        .text_size(rems(typography::CAPTION))
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            on_click(w, cx);
        })
        .child(coop_label);
    btn = if selected {
        btn.bg(p.tone.primary_subtle)
            .border_color(p.primary.opacity(0.5))
            .text_color(p.primary)
            .font_weight(FontWeight::MEDIUM)
    } else {
        btn.border_color(p.divider(p.border))
            .text_color(p.text.muted)
            .hover(|s| s.bg(p.surface.hover).text_color(p.foreground))
    };
    btn.into_any_element()
}

/// 渲染分组小标题。
pub(super) fn section_title(label: String, p: &Palette) -> AnyElement {
    div()
        .px(rems(space::SM))
        .pt(px(4.0))
        .pb(px(2.0))
        .text_size(rems(typography::CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text.muted)
        .child(label)
        .into_any_element()
}

/// 渲染作用域模式行（跟随当前活动标签页 / 仅全局）。
pub(super) fn render_mode_row(
    id: &'static str,
    icon: AppIcon,
    title: String,
    subtitle: String,
    active: bool,
    p: &Palette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut row = h_flex()
        .id(id)
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .justify_between()
        .items_center()
        .rounded(p.radius.sm)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .on_click(move |_, w, cx| on_click(w, cx));
    if active {
        row = row.bg(p.surface.selected);
    }
    row = row.child(
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(rems(space::XS))
            .items_start()
            .child(
                div()
                    .pt(px(2.0))
                    .flex_shrink_0()
                    .text_color(if active { p.primary } else { p.text.muted })
                    .child(AppIconElement::new(icon).small()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(rems(typography::BODY))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(p.foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.text.muted)
                            .child(subtitle),
                    ),
            ),
    );
    if active {
        row = row.child(
            div()
                .flex_shrink_0()
                .text_color(p.success)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::GREEN_CHECKMARK)).small()),
        );
    }
    row.into_any_element()
}

/// 「已连接 SSH 会话」列表行的只读展示状态。
pub(super) struct ConnectedRowParams<'a> {
    pub(super) idx: usize,
    pub(super) session: &'a ActiveAiSessionInfo,
    pub(super) is_pinned: bool,
    pub(super) is_primary: bool,
    pub(super) is_coop: bool,
}

/// 渲染「已连接 SSH 会话」列表行。
pub(super) fn render_connected_row(
    params: ConnectedRowParams<'_>,
    p: &Palette,
    on_pin: impl Fn(TabId, &mut Window, &mut App) + 'static,
    on_toggle_coop: impl Fn(TabId, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let ConnectedRowParams {
        idx,
        session: sess,
        is_pinned,
        is_primary,
        is_coop,
    } = params;
    let tid = sess.tab_id;
    let mut row = h_flex()
        .id(("ai-target-ssh", idx))
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .justify_between()
        .items_center()
        .rounded(p.radius.sm)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .on_click(move |_, w, cx| on_pin(tid, w, cx));
    if is_pinned {
        row = row.bg(p.surface.selected);
    }
    row = row.child(
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(rems(space::XS))
            .items_center()
            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(p.success))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(rems(typography::BODY))
                            .font_weight(if is_pinned {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(p.foreground)
                            .child(sess.host_name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.text.muted)
                            .child(sess.login.clone()),
                    ),
            ),
    );
    let mut trailing = h_flex().gap(px(4.0)).items_center().flex_shrink_0();
    if !is_primary {
        trailing = trailing.child(render_coop_toggle_btn(
            ("ai-target-coop", idx),
            is_coop,
            p,
            move |w, cx| on_toggle_coop(tid, w, cx),
        ));
    }
    if is_pinned {
        trailing = trailing.child(
            div()
                .text_color(p.success)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::GREEN_CHECKMARK)).small()),
        );
    }
    row.child(trailing).into_any_element()
}

/// 渲染「快速插入 @ 提及目标」列表行（本机、容器引擎、未连接的已保存 SSH 主机）。
pub(super) fn render_other_row(
    idx: usize,
    item: &AiMentionCandidate,
    is_coop_saved: bool,
    p: &Palette,
    on_insert_mention: impl Fn(String, &mut Window, &mut App) + 'static,
    on_toggle_coop_session: impl Fn(SessionId, &mut Window, &mut App) + 'static,
    on_connect_and_pin: impl Fn(SessionId, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let token = item.token.clone();
    let (icon, display_name) = match item.kind {
        AiMentionKind::Local => (
            AppIcon::Domain(DomainIcon::TERMINAL),
            format!("{} (@{})", item.detail, item.token),
        ),
        AiMentionKind::ContainerEngine => (
            AppIcon::Custom(CustomIcon::DOCKER),
            format!("Docker · {}", item.label),
        ),
        AiMentionKind::SshHost { .. } => {
            (AppIcon::Ui(UiIcon::WEB_SERVER), format!("@{}", item.token))
        }
    };
    let mut trailing = h_flex().gap(px(4.0)).items_center().flex_shrink_0().child(
        div()
            .max_w(px(130.0))
            .truncate()
            .text_size(rems(typography::CAPTION))
            .text_color(p.text.muted)
            .child(item.detail.clone()),
    );
    if let AiMentionKind::SshHost {
        connected: false,
        session_id,
    } = item.kind
    {
        trailing = trailing
            .child(render_coop_toggle_btn(
                ("ai-target-saved-coop", idx),
                is_coop_saved,
                p,
                move |w, cx| on_toggle_coop_session(session_id, w, cx),
            ))
            .child(
                h_flex()
                    .id(("ai-target-connect-pin", idx))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(p.radius.sm)
                    .border_1()
                    .border_color(p.divider(p.border))
                    .cursor_pointer()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.primary)
                    .hover(|s| {
                        s.bg(p.tone.primary_subtle)
                            .border_color(p.primary.opacity(0.5))
                    })
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        on_connect_and_pin(session_id, w, cx);
                    })
                    .child(rust_i18n::t!("ai.target_connect_and_pin").to_string()),
            );
    }
    h_flex()
        .id(("ai-target-other", idx))
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .justify_between()
        .items_center()
        .rounded(p.radius.sm)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .on_click(move |_, w, cx| on_insert_mention(token.clone(), w, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(rems(space::XS))
                .items_center()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(icon).small()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(rems(typography::BODY))
                        .text_color(p.foreground)
                        .child(display_name),
                ),
        )
        .child(trailing)
        .into_any_element()
}
