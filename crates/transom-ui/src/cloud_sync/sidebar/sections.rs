//! 云同步侧边栏操作区与冲突卡片渲染。

use super::super::entity::{CloudSyncEvent, CloudSyncSidebarAction, CloudSyncView};
use super::history::short_hash;
use crate::palette::Palette;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Disableable;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::*;
use transom_core::{SyncCheckReport, SyncRelation};
use transom_ui_icons::{AppIcon, AppIconElement, CustomIcon, UiIcon};

/// 图标在左、文字在右的紧凑按钮内容。
pub(super) fn icon_label(icon: AppIcon, label: String) -> AnyElement {
    h_flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(AppIconElement::new(icon).xsmall())
        .child(label)
        .into_any_element()
}

fn action_button(
    id: &'static str,
    icon: AppIcon,
    label_key: &str,
    action: CloudSyncSidebarAction,
    disabled: bool,
    cx: &mut Context<CloudSyncView>,
) -> AnyElement {
    Button::new(id)
        .small()
        .outline()
        .w_full()
        .disabled(disabled)
        .child(icon_label(icon, rust_i18n::t!(label_key).to_string()))
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(CloudSyncEvent::TriggerAction(action));
        }))
        .into_any_element()
}

pub(super) fn render_cloud_sync_actions(
    git_active: bool,
    running: bool,
    enabled: bool,
    cx: &mut Context<CloudSyncView>,
    p: &Palette,
) -> AnyElement {
    let disabled = running || !enabled;
    let mut actions = v_flex()
        .w_full()
        .gap_1p5()
        .p_3()
        .border_color(p.divider(p.sidebar_border))
        .border_b_1();

    if git_active {
        actions = actions.child(action_button(
            "cloud-sync-git-now",
            AppIcon::Ui(UiIcon::VCS),
            "sync.git_sync_now",
            CloudSyncSidebarAction::GitSyncNow,
            disabled,
            cx,
        ));
    } else {
        actions = actions
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .child(div().flex_1().child(action_button(
                        "cloud-sync-check",
                        AppIcon::Ui(UiIcon::REFRESH),
                        "sync.check",
                        CloudSyncSidebarAction::Check,
                        disabled,
                        cx,
                    )))
                    .child(div().flex_1().child(action_button(
                        "cloud-sync-test",
                        AppIcon::Custom(CustomIcon::CONNECTION_TEST),
                        "sync.test",
                        CloudSyncSidebarAction::Test,
                        disabled,
                        cx,
                    ))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .child(div().flex_1().child(action_button(
                        "cloud-sync-push",
                        AppIcon::Ui(UiIcon::UPLOAD),
                        "sync.push",
                        CloudSyncSidebarAction::Push,
                        disabled,
                        cx,
                    )))
                    .child(div().flex_1().child(action_button(
                        "cloud-sync-pull",
                        AppIcon::Ui(UiIcon::DOWNLOAD),
                        "sync.pull",
                        CloudSyncSidebarAction::Pull,
                        disabled,
                        cx,
                    ))),
            );
    }

    actions
        .child(
            Button::new("cloud-sync-settings")
                .small()
                .ghost()
                .w_full()
                .child(icon_label(
                    AppIcon::Ui(UiIcon::SETTINGS),
                    rust_i18n::t!("sync.open_settings").to_string(),
                ))
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(CloudSyncEvent::OpenSettings);
                })),
        )
        .into_any_element()
}

pub(super) fn render_conflict_card(
    p: &Palette,
    conflict: &SyncCheckReport,
    running: bool,
    cx: &mut Context<CloudSyncView>,
) -> AnyElement {
    let remote = conflict.remote_summary.as_ref().map_or_else(
        || rust_i18n::t!("sync.remote_absent").to_string(),
        |summary| {
            rust_i18n::t!(
                "sync.remote_summary",
                sessions = summary.sessions,
                folders = summary.folders
            )
            .to_string()
        },
    );
    let title = if conflict.relation == SyncRelation::RemoteMissing {
        rust_i18n::t!("sync.conflict_remote_missing").to_string()
    } else {
        rust_i18n::t!("sync.conflict_diverged").to_string()
    };
    v_flex()
        .m_2()
        .rounded_md()
        .border_1()
        .border_color(p.warning)
        .bg(p.background)
        .p_3()
        .gap_2()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.warning)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.muted_foreground)
                .child(rust_i18n::t!(
                    "sync.conflict_local_summary",
                    sessions = conflict.local_summary.sessions,
                    folders = conflict.local_summary.folders
                )),
        )
        .child(div().text_xs().text_color(p.muted_foreground).child(remote))
        .child(
            div()
                .font_family("monospace")
                .text_xs()
                .text_color(p.muted_foreground)
                .child(format!(
                    "{} / {}",
                    short_hash(&conflict.local_hash),
                    conflict
                        .remote_hash
                        .as_deref()
                        .map(short_hash)
                        .unwrap_or_else(|| "--".to_string())
                )),
        )
        .child(
            h_flex()
                .gap_1()
                .child(
                    Button::new("cloud-sync-force-pull")
                        .small()
                        .label(rust_i18n::t!("sync.download_remote_version").to_string())
                        .disabled(running)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(CloudSyncEvent::TriggerAction(
                                CloudSyncSidebarAction::ForcePull,
                            ));
                        })),
                )
                .child(
                    Button::new("cloud-sync-force-push")
                        .small()
                        .primary()
                        .label(rust_i18n::t!("sync.upload_local_version").to_string())
                        .disabled(running)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(CloudSyncEvent::TriggerAction(
                                CloudSyncSidebarAction::ForcePush,
                            ));
                        })),
                ),
        )
        .into_any_element()
}
