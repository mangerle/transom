//! AI 面板目标会话选择器弹层：支持跟随活动终端、仅全局、锁定主会话、多机协同勾选与关键词搜索过滤。

mod rows;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::base::v_flex;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::*;
use transom_core::{SessionId, TabId};
use transom_ui_icons::{AppIcon, AppIconElement, DomainIcon, UiIcon};

use self::rows::{
    ConnectedRowParams, render_connected_row, render_mode_row, render_other_row, section_title,
};
use crate::app::ai::mention_menu::{AiMentionCandidate, AiMentionKind};
use crate::app::ai::state::{ActiveAiSessionInfo, AiTargetMode};
use crate::app::ai::view::AiAssistantView;
use crate::palette::Palette;
use crate::search::any_field_matches;
use crate::theme::tokens::{space, typography};

/// 目标会话选择器弹层渲染参数。
pub(in crate::app::ai) struct TargetSessionPopupParams<'a> {
    pub(in crate::app::ai) target_mode: AiTargetMode,
    pub(in crate::app::ai) workspace_active_session: Option<&'a ActiveAiSessionInfo>,
    pub(in crate::app::ai) active_session: Option<&'a ActiveAiSessionInfo>,
    pub(in crate::app::ai) connected_sessions: &'a [ActiveAiSessionInfo],
    pub(in crate::app::ai) extra_scope_tabs: &'a HashSet<TabId>,
    pub(in crate::app::ai) extra_scope_sessions: &'a HashSet<SessionId>,
    pub(in crate::app::ai) mention_candidates: &'a [AiMentionCandidate],
    pub(in crate::app::ai) search_input: &'a Entity<InputState>,
    pub(in crate::app::ai) search_query: &'a str,
    pub(in crate::app::ai) p: &'a Palette,
}

/// 目标会话选择器弹层的单参数交互回调。
type PopupCallback<T> = Box<dyn Fn(T, &mut Window, &mut App)>;

/// 目标会话选择器弹层交互回调集合。
pub(in crate::app::ai) struct TargetSessionPopupActions {
    pub(in crate::app::ai) on_select_mode: PopupCallback<AiTargetMode>,
    pub(in crate::app::ai) on_toggle_coop: PopupCallback<TabId>,
    pub(in crate::app::ai) on_toggle_coop_session: PopupCallback<SessionId>,
    pub(in crate::app::ai) on_insert_mention: PopupCallback<String>,
    pub(in crate::app::ai) on_connect_and_pin: PopupCallback<SessionId>,
}

/// 初始化目标会话选择器弹层的搜索输入框与内容变更订阅。
pub(in crate::app::ai) fn init_target_search_input(
    window: &mut Window,
    cx: &mut Context<AiAssistantView>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(rust_i18n::t!("ai.target_search_placeholder").to_string())
    });
    let sub = cx.subscribe_in(&input, window, |_, _, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::Change) {
            cx.notify();
        }
    });
    (input, sub)
}

/// 按搜索关键词过滤已连接会话（大小写不敏感匹配主机名与登录地址）。
pub(super) fn filter_connected_sessions<'a>(
    sessions: &'a [ActiveAiSessionInfo],
    query_lower: &str,
) -> Vec<&'a ActiveAiSessionInfo> {
    sessions
        .iter()
        .filter(|s| any_field_matches(query_lower, [s.host_name.as_str(), s.login.as_str()]))
        .collect()
}

/// 收集并过滤其他可提及目标：优先本机与容器引擎，随后展示全部匹配的未连接已保存 SSH 主机。
pub(super) fn filter_other_targets<'a>(
    candidates: &'a [AiMentionCandidate],
    query_lower: &str,
) -> Vec<&'a AiMentionCandidate> {
    let matches_query = |c: &&AiMentionCandidate| {
        any_field_matches(
            query_lower,
            [c.token.as_str(), c.label.as_str(), c.detail.as_str()],
        )
    };
    let mut out: Vec<&AiMentionCandidate> = candidates
        .iter()
        .filter(|c| {
            matches!(
                c.kind,
                AiMentionKind::Local | AiMentionKind::ContainerEngine
            )
        })
        .filter(matches_query)
        .collect();
    out.extend(
        candidates
            .iter()
            .filter(|c| {
                matches!(
                    c.kind,
                    AiMentionKind::SshHost {
                        connected: false,
                        ..
                    }
                )
            })
            .filter(matches_query),
    );
    out
}

/// 渲染输入卡片正上方的「目标会话选择器」浮层。
pub(in crate::app::ai) fn render_target_session_popup(
    params: TargetSessionPopupParams<'_>,
    actions: TargetSessionPopupActions,
) -> AnyElement {
    let p = params.p;
    let on_select_mode = Rc::new(actions.on_select_mode);
    let on_toggle_coop = Rc::new(actions.on_toggle_coop);
    let on_toggle_coop_session = Rc::new(actions.on_toggle_coop_session);
    let on_insert_mention = Rc::new(actions.on_insert_mention);
    let on_connect_and_pin = Rc::new(actions.on_connect_and_pin);

    let follow_sub = params
        .workspace_active_session
        .map(|s| format!("{} · {}", s.host_name, s.login))
        .unwrap_or_else(|| rust_i18n::t!("ai.target_follow_tab_none").to_string());

    let pick_follow = on_select_mode.clone();
    let pick_global = on_select_mode.clone();

    let mut fixed_header = v_flex()
        .w_full()
        .gap(px(2.0))
        .child(section_title(
            rust_i18n::t!("ai.target_popup_auto_section").to_string(),
            p,
        ))
        .child(render_mode_row(
            "ai-target-follow",
            AppIcon::Ui(UiIcon::LAYOUT),
            rust_i18n::t!("ai.target_follow_tab").to_string(),
            follow_sub,
            params.target_mode == AiTargetMode::FollowActiveTab,
            p,
            move |w, cx| pick_follow(AiTargetMode::FollowActiveTab, w, cx),
        ))
        .child(render_mode_row(
            "ai-target-global",
            AppIcon::Domain(DomainIcon::TERMINAL),
            rust_i18n::t!("ai.target_global_only").to_string(),
            rust_i18n::t!("ai.target_global_only_desc").to_string(),
            params.target_mode == AiTargetMode::GlobalOnly,
            p,
            move |w, cx| pick_global(AiTargetMode::GlobalOnly, w, cx),
        ));

    let query_lower = params.search_query.trim().to_lowercase();
    let has_any_targets = !params.connected_sessions.is_empty()
        || params.mention_candidates.iter().any(|c| {
            matches!(
                c.kind,
                AiMentionKind::Local
                    | AiMentionKind::ContainerEngine
                    | AiMentionKind::SshHost {
                        connected: false,
                        ..
                    }
            )
        });
    let filtered_connected = filter_connected_sessions(params.connected_sessions, &query_lower);
    let other_targets = filter_other_targets(params.mention_candidates, &query_lower);

    let mut scroll_list = v_flex()
        .w_full()
        .max_h(px(220.0))
        .overflow_y_scrollbar()
        .gap(px(2.0));
    let mut has_scroll_items = false;

    if !filtered_connected.is_empty() {
        has_scroll_items = true;
        let primary_tab = params.active_session.map(|s| s.tab_id);
        scroll_list = scroll_list.child(section_title(
            rust_i18n::t!("ai.target_connected_section").to_string(),
            p,
        ));
        for (idx, sess) in filtered_connected.into_iter().enumerate() {
            let tid = sess.tab_id;
            let pick_pin = on_select_mode.clone();
            let toggle_coop = on_toggle_coop.clone();
            scroll_list = scroll_list.child(render_connected_row(
                ConnectedRowParams {
                    idx,
                    session: sess,
                    is_pinned: params.target_mode == AiTargetMode::PinnedTab(tid),
                    is_primary: primary_tab == Some(tid),
                    is_coop: params.extra_scope_tabs.contains(&tid),
                },
                p,
                move |tab_id, w, cx| pick_pin(AiTargetMode::PinnedTab(tab_id), w, cx),
                move |tab_id, w, cx| toggle_coop(tab_id, w, cx),
            ));
        }
    }

    if !other_targets.is_empty() {
        if has_scroll_items {
            scroll_list = scroll_list.child(
                div()
                    .w_full()
                    .h(px(1.0))
                    .my(px(2.0))
                    .bg(p.divider(p.border)),
            );
        }
        has_scroll_items = true;
        scroll_list = scroll_list.child(section_title(
            rust_i18n::t!("ai.target_other_section").to_string(),
            p,
        ));
        for (idx, item) in other_targets.into_iter().enumerate() {
            let is_coop_saved = match item.kind {
                AiMentionKind::SshHost {
                    connected: false,
                    session_id,
                } => params.extra_scope_sessions.contains(&session_id),
                _ => false,
            };
            let pick_mention = on_insert_mention.clone();
            let toggle_saved = on_toggle_coop_session.clone();
            let connect_pin = on_connect_and_pin.clone();
            scroll_list = scroll_list.child(render_other_row(
                idx,
                item,
                is_coop_saved,
                p,
                move |token, w, cx| pick_mention(token, w, cx),
                move |sid, w, cx| toggle_saved(sid, w, cx),
                move |sid, w, cx| connect_pin(sid, w, cx),
            ));
        }
    }

    if has_any_targets {
        if !has_scroll_items && !query_lower.is_empty() {
            scroll_list = scroll_list.child(
                div()
                    .w_full()
                    .px(rems(space::SM))
                    .py(rems(space::SM))
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.target_search_empty").to_string()),
            );
        }
        fixed_header = fixed_header
            .child(
                div()
                    .w_full()
                    .h(px(1.0))
                    .my(px(2.0))
                    .bg(p.divider(p.border)),
            )
            .child(
                div().w_full().px(rems(space::XS)).pb(px(4.0)).child(
                    Input::new(params.search_input)
                        .small()
                        .cleanable(true)
                        .prefix(
                            AppIconElement::new(AppIcon::Ui(UiIcon::SEARCH))
                                .xsmall()
                                .text_color(p.text.muted),
                        ),
                ),
            )
            .child(scroll_list);
    }

    v_flex()
        .w_full()
        .p(rems(space::XXS))
        .rounded(p.radius.md)
        .bg(p.surface.floating)
        .border_1()
        .border_color(p.border)
        .shadow_md()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(fixed_header)
        .into_any_element()
}
