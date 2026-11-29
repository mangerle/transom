//! 监控面板抽屉宽度与独立标签页最大化/停靠切换。

use crate::app::app_settings;
use crate::app::update_app_settings;
use crate::app::{AppShell, AppState, WorkspaceTab};
use gpui_kit::{Context, Window};
use transom_core::TabId;

/// 面板已改好宽度后，外壳侧同步持久化并让分栏重新分配尺寸。
///
/// 宽度请求由面板发出（见 `MonitorView::set_drawer_width`）；面板每帧还会用
/// `ResizableState` 的实测宽度校验自身状态。两侧必须在这里对齐：只落盘不改
/// 状态会让面板一直以为宽度没生效，从而每帧重复请求。
pub(crate) fn apply_monitor_drawer_width(
    app_state: &mut AppState,
    new_width: f32,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    update_app_settings(cx, |s| s.monitor.drawer_width = new_width);
    app_state.persist_layout_settings(cx);
    let panels_state = if app_settings(cx).window.sftp_panel_side.is_left() {
        app_state.ui.workspace_panels_left.clone()
    } else {
        app_state.ui.workspace_panels.clone()
    };
    let panel_count = panels_state.read(cx).sizes().len();
    if panel_count > 0 {
        let monitor_ix = panel_count - 1;
        panels_state.update(cx, |state, cx| {
            state.resize_panel(monitor_ix, gpui_kit::px(new_width), window, cx);
        });
    }
    // 以尺寸表实际生效的宽度回写面板状态与设置。
    //
    // 设计原理（Why）：面板每帧用实测宽度校验自身状态，发现差异就再发一次
    // `DrawerWidthChanged`。若这里只改设置、不回写面板状态，状态会一直停在
    // 旧值：宽度按钮点下去当帧就被实测值覆盖，拖动分隔条时每帧都会重新请求
    // 一次同值宽度并落盘，表现为鼠标拖不动、按钮像没反应。
    let applied = panels_state
        .read(cx)
        .sizes()
        .last()
        .copied()
        .map(|width| width.as_f32())
        .unwrap_or(new_width);
    if (applied - new_width).abs() > 0.5 {
        update_app_settings(cx, |s| s.monitor.drawer_width = applied);
    }
    app_state
        .features
        .monitor
        .update(cx, |view, _| view.adopt_drawer_width(applied));
    cx.notify();
}

/// 将监控抽屉脱离为全屏独立的 Workspace Tab。
pub(crate) fn maximize_monitor_to_tab(
    app_state: &mut AppState,
    _window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    // 1. 寻找当前关联的主机会话 TabId
    let target_tab_id = app_state
        .workspace
        .monitor_target_tab(app_state.workspace.active_tab);

    let Some(target_tab_id) = target_tab_id else {
        return;
    };

    // 2. 如果已经存在针对该 target_tab_id 的监控 Tab，直接切过去
    if let Some(existing) = app_state.workspace.tabs.iter().find(|tab| {
        tab.monitor()
            .is_some_and(|monitor| monitor.target_tab_id == target_tab_id)
    }) {
        let existing_id = existing.id;
        app_state.ui.window_requests.push_activate_tab(existing_id);
        cx.notify();
        return;
    }

    // 3. 构建全屏监控独立标签页
    let Some(target_tab) = app_state.workspace.tab(target_tab_id) else {
        return;
    };
    let target_title = target_tab.display_name();
    let Some(target_session) = target_tab.session().cloned() else {
        return;
    };
    let target_connection_id = target_tab.connection_id();

    let monitor_tab_id = TabId::new();
    let tab_title = rust_i18n::t!("monitor.view.tab_name", host = &target_title).to_string();

    let new_tab = WorkspaceTab::new_monitor(
        monitor_tab_id,
        tab_title,
        target_tab_id,
        target_session,
        target_connection_id,
    );

    app_state.workspace.create_group_for_tab(&new_tab);
    app_state.workspace.tabs.push(new_tab);
    app_state
        .ui
        .window_requests
        .push_activate_tab(monitor_tab_id);
    cx.notify();
}

/// 将全屏监控独立标签页收回并停靠为右侧抽屉。
pub(crate) fn dock_monitor_to_drawer(
    app_state: &mut AppState,
    tab_id: TabId,
    target_tab_id: TabId,
    _window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    // 抽屉的开合由面板在调用前写好；这里只做标签切换与关闭。
    // 2. 切回原会话标签页
    if app_state.workspace.tab(target_tab_id).is_some() {
        app_state
            .ui
            .window_requests
            .push_activate_tab(target_tab_id);
    }

    // 3. 关闭全屏监控 Tab
    app_state.ui.window_requests.push_close_pane(tab_id);
    cx.notify();
}
