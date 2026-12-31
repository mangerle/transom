//! 云同步侧边栏：状态、手动操作、冲突处理与活动历史。

mod history;
mod sections;

use history::{history_filter_key, render_history_row, sync_state_color, sync_state_label};
use sections::{icon_label, render_cloud_sync_actions, render_conflict_card};

use super::entity::{CloudSyncEvent, CloudSyncView};
use super::history::{SyncHistoryEntry, SyncHistoryStatus};
use super::state::SyncHistoryFilter;
use crate::app::app_settings;
use crate::palette::Palette;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, CustomIcon, UiIcon};

/// 渲染云同步侧边栏实体；配置入口经事件回到外壳直达云同步设置页。
pub(super) fn render_cloud_sync_sidebar_view(
    view: &mut CloudSyncView,
    _window: &mut Window,
    cx: &mut Context<CloudSyncView>,
    p: &Palette,
) -> AnyElement {
    let settings = app_settings(cx).sync.clone();
    let state = &view.state;
    let running = state.is_running();
    let git_active =
        settings.active_channel == transom_core::SyncChannel::Git && settings.git.is_some();
    let configured = git_active || settings.has_endpoint();
    let activated = settings.enabled;
    let enabled = activated && configured;
    let conflict = state.conflict.clone();
    let message = state.message.clone();
    let history = state.history.clone();
    let expanded = state.expanded_history.clone();
    let filter = state.history_filter;
    let limit = state.history_visible_limit;
    let status = state.status;
    let state_label = sync_state_label(activated, configured, conflict.is_some(), running, status);
    let state_color = sync_state_color(
        p,
        activated,
        configured,
        conflict.is_some(),
        running,
        status,
    );
    let provider = if git_active {
        "GIT".to_string()
    } else {
        settings.active_endpoint().map_or_else(
            || rust_i18n::t!("sync.not_configured").to_string(),
            |endpoint| endpoint.provider_key().to_uppercase(),
        )
    };
    let baseline = settings.active_baseline();
    let last_success = baseline
        .last_push_at
        .into_iter()
        .chain(baseline.last_pull_at)
        .max()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| rust_i18n::t!("sync.never").to_string());

    let header = render_cloud_sync_header(
        p,
        CloudSyncHeaderProps {
            state_color,
            state_label,
            provider,
            last_success: &last_success,
            device_name: &settings.device_name,
            status,
            message,
        },
    );
    let actions = render_cloud_sync_actions(git_active, running, enabled, cx, p);
    let conflict_card = conflict.map(|conflict| render_conflict_card(p, &conflict, running, cx));
    let (filters, rows) =
        render_cloud_sync_history_section(p, history, &expanded, filter, limit, cx);

    v_flex()
        .size_full()
        .overflow_hidden()
        .bg(p.background)
        .text_color(p.foreground)
        .child(header)
        .child(actions)
        .when_some(conflict_card, |this, card| this.child(card))
        .when(!enabled, |this| {
            this.child(
                div().px_3().pt_2().child(
                    Button::new("cloud-sync-open-settings-disabled")
                        .small()
                        .primary()
                        .w_full()
                        .child(icon_label(
                            AppIcon::Ui(UiIcon::SETTINGS),
                            rust_i18n::t!("sync.configure_now").to_string(),
                        ))
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(CloudSyncEvent::OpenSettings);
                        })),
                ),
            )
        })
        .child(filters)
        .child(
            div()
                .id("cloud-sync-history-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(rows),
        )
        .into_any_element()
}

struct CloudSyncHeaderProps<'a> {
    state_color: Hsla,
    state_label: String,
    provider: String,
    last_success: &'a str,
    device_name: &'a str,
    status: SyncHistoryStatus,
    message: Option<String>,
}

fn render_cloud_sync_header(p: &Palette, props: CloudSyncHeaderProps<'_>) -> AnyElement {
    let CloudSyncHeaderProps {
        state_color,
        state_label,
        provider,
        last_success,
        device_name,
        status,
        message,
    } = props;
    let is_failed = status == SyncHistoryStatus::Failed;
    v_flex()
        .w_full()
        .gap_2()
        .p_3()
        .border_color(p.divider(p.sidebar_border))
        .border_b_1()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().size(px(8.0)).rounded_full().bg(state_color))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.sidebar_foreground)
                                .child(state_label),
                        ),
                )
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded(p.radius.sm)
                        .bg(p.surface.subtle)
                        .border_1()
                        .border_color(p.stroke.subtle)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.muted_foreground)
                        .child(provider),
                ),
        )
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .child(meta_kv_row(
                    rust_i18n::t!("sync.last_success_label").to_string(),
                    last_success.to_string(),
                    p,
                ))
                .child(meta_kv_row(
                    rust_i18n::t!("sync.device_label").to_string(),
                    device_name.to_string(),
                    p,
                )),
        )
        .when_some(
            message.filter(|message| !message.trim().is_empty()),
            |this, message| this.child(render_status_banner(message, is_failed, p)),
        )
        .into_any_element()
}

fn meta_kv_row(label: String, value: String, p: &Palette) -> AnyElement {
    h_flex()
        .w_full()
        .justify_between()
        .items_center()
        .gap_2()
        .text_xs()
        .child(div().text_color(p.muted_foreground).child(label))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(p.foreground)
                .child(value),
        )
        .into_any_element()
}

fn render_status_banner(message: String, is_failed: bool, p: &Palette) -> AnyElement {
    let (bg, border, fg) = if is_failed {
        (p.tone.danger_subtle, p.danger.opacity(0.35), p.danger)
    } else {
        (p.surface.subtle, p.stroke.subtle, p.muted_foreground)
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_1p5()
        .px_2p5()
        .py_2()
        .rounded(p.radius.sm)
        .bg(bg)
        .border_1()
        .border_color(border)
        .when(is_failed, |this| {
            this.child(
                div().mt(px(2.0)).flex_none().child(
                    AppIconElement::new(AppIcon::Ui(UiIcon::ERROR))
                        .xsmall()
                        .text_color(fg),
                ),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .line_height(px(17.0))
                .text_color(fg)
                .child(message),
        )
        .into_any_element()
}

fn render_cloud_sync_history_section(
    p: &Palette,
    history: Vec<SyncHistoryEntry>,
    expanded: &std::collections::HashSet<String>,
    filter: SyncHistoryFilter,
    limit: usize,
    cx: &mut Context<CloudSyncView>,
) -> (AnyElement, AnyElement) {
    let has_any_history = !history.is_empty();
    let filter_options = [
        (SyncHistoryFilter::All, rust_i18n::t!("sync.history_all")),
        (
            SyncHistoryFilter::Success,
            rust_i18n::t!("sync.history_success"),
        ),
        (
            SyncHistoryFilter::Failed,
            rust_i18n::t!("sync.history_failed"),
        ),
        (
            SyncHistoryFilter::Conflict,
            rust_i18n::t!("sync.history_conflict"),
        ),
    ];
    let matching: Vec<SyncHistoryEntry> = history
        .into_iter()
        .filter(|entry| filter.matches(entry))
        .collect();
    let matching_count = matching.len();
    let mut rows = v_flex().w_full();
    if matching.is_empty() {
        rows = rows.child(crate::widgets::empty_state(
            AppIcon::Custom(CustomIcon::CLOUD),
            rust_i18n::t!("sync.history_empty").to_string(),
            rust_i18n::t!("sync.history_empty_hint").to_string(),
            p,
        ));
    } else {
        for entry in matching.into_iter().take(limit) {
            let id = entry.id.clone();
            let is_expanded = expanded.contains(&id);
            rows = rows.child(render_history_row(
                p,
                entry,
                is_expanded,
                cx.listener(move |this, _, _, cx| {
                    this.toggle_history(&id, cx);
                }),
            ));
        }
        if matching_count > limit {
            rows = rows.child(
                div().p_2().child(
                    Button::new("cloud-sync-history-more")
                        .ghost()
                        .small()
                        .w_full()
                        .label(rust_i18n::t!("sync.history_more").to_string())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_more_history(cx);
                        })),
                ),
            );
        }
    }

    let filters = v_flex()
        .w_full()
        .gap_1p5()
        .px_3()
        .py_2()
        .border_color(p.divider(p.sidebar_border))
        .border_b_1()
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.sidebar_foreground)
                        .child(rust_i18n::t!("sync.history_title").to_string()),
                )
                .when(has_any_history, |this| {
                    this.child(
                        Button::new("cloud-sync-history-clear")
                            .xsmall()
                            .ghost()
                            .child(icon_label(
                                AppIcon::Ui(UiIcon::DELETE),
                                rust_i18n::t!("sync.history_clear").to_string(),
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_history(cx);
                            })),
                    )
                }),
        )
        .child(
            h_flex()
                .w_full()
                .gap_1()
                .flex_wrap()
                .children(filter_options.into_iter().map(|(value, label)| {
                    Button::new(format!("cloud-sync-filter-{}", history_filter_key(value)))
                        .xsmall()
                        .when(value == filter, |button| button.secondary())
                        .when(value != filter, |button| button.ghost())
                        .label(label.to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_history_filter(value, cx);
                        }))
                        .into_any_element()
                })),
        )
        .into_any_element();

    (filters, rows.into_any_element())
}
