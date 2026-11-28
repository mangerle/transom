//! UI 侧强类型软件动作执行器。
//!
//! 设计原理（Why）：控制平面只向 UI 发送必须依赖窗口、终端实体或界面本地状态的强类型
//! 意图；领域写操作与持久化由控制平面完成。UI 层不再解析无类型动作字符串，也不直接
//! 保存会话目录。

use gpui_kit::App;
use serde_json::{Value, json};
use transom_core::{
    AiUiActionRequest, AiWorkspaceAction, AiWorkspacePanel, CloudPullMode, CloudPushMode,
    HostCommand, SftpCommand, SplitAxis, SyncCommand, SyncTrigger, TabId, TransferId,
};

use crate::app::{AppState, update_app_settings};
use crate::sidebar::{SessionSidebarEvent, SidebarSection};

/// 单次 AI 查询返回的最大传输任务数，完整队列仍以 `total` 告知调用方。
const MAX_AI_TRANSFER_ROWS: usize = 200;

/// 在 GPUI 主线程执行控制平面发来的强类型 UI 动作。
pub(crate) fn handle_app_action(
    state: &mut AppState,
    action: AiUiActionRequest,
    cx: &mut App,
) -> Result<String, String> {
    match action {
        AiUiActionRequest::ReloadCatalog { catalog } => {
            state.session.catalog = *catalog;
            state.session.catalog_revision = state.session.catalog_revision.saturating_add(1);
            state.session.sidebar.rows_cache = None;
            Ok("Catalog reloaded".to_owned())
        }
        AiUiActionRequest::ReloadSettings { settings } => {
            update_app_settings(cx, |current| *current = *settings);
            Ok("Settings reloaded".to_owned())
        }
        AiUiActionRequest::SyncPush { settings } => {
            state.send_command(SyncCommand::CloudSyncPush {
                settings: *settings,
                catalog: state.session.catalog.clone(),
                trigger: SyncTrigger::Manual,
                mode: CloudPushMode::Merge,
            });
            Ok("Cloud sync push queued".to_owned())
        }
        AiUiActionRequest::SyncPull { settings } => {
            state.send_command(SyncCommand::CloudSyncPull {
                settings: *settings,
                trigger: SyncTrigger::Manual,
                mode: CloudPullMode::Merge,
            });
            Ok("Cloud sync pull queued".to_owned())
        }
        AiUiActionRequest::Workspace(action) => handle_workspace(state, action, cx),
        AiUiActionRequest::SetHostSampling { enabled } => {
            state.features.stats_sampling = enabled;
            state.send_command(HostCommand::SetStatsSampling { enabled });
            Ok(format!("Host stats sampling enabled={enabled}"))
        }
        AiUiActionRequest::ListSftpTransfers { tab_id } => list_sftp_transfers(state, tab_id, cx),
        AiUiActionRequest::CancelSftpTransfer {
            tab_id,
            transfer_id,
        } => {
            let op_id = uuid::Uuid::parse_str(transfer_id.trim())
                .map(TransferId::from)
                .map_err(|error| format!("Invalid transfer_id `{transfer_id}`: {error}"))?;
            state.send_command(SftpCommand::SftpCancel { tab_id, op_id });
            Ok(format!("Requested transfer cancel: {op_id}"))
        }
        AiUiActionRequest::OpenContainerExecTerminal => {
            state
                .session
                .sidebar
                .show_section(SidebarSection::Containers);
            Ok("Switched to container sidebar".to_owned())
        }
    }
}

fn handle_workspace(
    state: &mut AppState,
    action: AiWorkspaceAction,
    cx: &mut App,
) -> Result<String, String> {
    match action {
        AiWorkspaceAction::ListTabs => {
            let active = state.workspace.active_tab;
            let list: Vec<Value> = state
                .workspace
                .tabs
                .iter()
                .map(|tab| {
                    json!({
                        "tab_id": tab.id.to_string(),
                        "title": tab.display_name(),
                        "active": Some(tab.id) == active,
                        "session_id": tab.session_id().map(|id| id.to_string()),
                    })
                })
                .collect();
            serde_json::to_string_pretty(&list).map_err(|error| error.to_string())
        }
        AiWorkspaceAction::ConnectSession { session_id, name } => {
            let session_id = session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let name = name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            if session_id.is_none() && name.is_none() {
                return Err("connect_session requires session_id or name".to_owned());
            }
            let found = state
                .session
                .catalog
                .sessions
                .iter()
                .find(|session| {
                    session_id.is_some_and(|id| session.id.to_string() == id)
                        || name.is_some_and(|name| session.name == name)
                })
                .ok_or_else(|| "Matching saved session not found".to_owned())?;
            let label = found.name.clone();
            state
                .ui
                .window_requests
                .push_session_sidebar(SessionSidebarEvent::ConnectSession(found.id));
            Ok(format!("Connecting session: {label}"))
        }
        AiWorkspaceAction::OpenLocalTerminal { cwd } => {
            state.ui.window_requests.push_local_terminal(cwd);
            Ok("Opened new local terminal tab".to_owned())
        }
        AiWorkspaceAction::SwitchTab { tab_id } => {
            state.ui.window_requests.push_activate_tab(tab_id);
            Ok(format!("Switched to tab: {tab_id}"))
        }
        AiWorkspaceAction::CloseTab { tab_id } => {
            state.ui.window_requests.push_close_tab(tab_id);
            Ok(format!("Closed tab: {tab_id}"))
        }
        AiWorkspaceAction::SplitPane { axis } => {
            state
                .ui
                .window_requests
                .push_split_active_pane(axis.unwrap_or(SplitAxis::Horizontal));
            Ok("Split pane requested".to_owned())
        }
        AiWorkspaceAction::OpenPanel { panel } => {
            open_panel(state, panel.unwrap_or(AiWorkspacePanel::Sessions), cx)
        }
        AiWorkspaceAction::SendTerminalInput { tab_id, input } => {
            let tab_id = tab_id
                .or(state.workspace.active_tab)
                .ok_or_else(|| "No active tab".to_owned())?;
            let view = state
                .workspace
                .tab(tab_id)
                .and_then(|tab| tab.terminal())
                .ok_or_else(|| "Target tab has no terminal view".to_owned())?;
            if view.update(cx, |view, cx| view.send_text(&input, cx)) {
                Ok("Sent input to terminal".to_owned())
            } else {
                Err("Terminal not ready for input".to_owned())
            }
        }
    }
}

fn open_panel(
    state: &mut AppState,
    panel: AiWorkspacePanel,
    cx: &mut App,
) -> Result<String, String> {
    match panel {
        AiWorkspacePanel::Sessions => state.session.sidebar.show_section(SidebarSection::Sessions),
        AiWorkspacePanel::Containers => state
            .session
            .sidebar
            .show_section(SidebarSection::Containers),
        AiWorkspacePanel::Git => state.session.sidebar.show_section(SidebarSection::Git),
        AiWorkspacePanel::Api => state
            .session
            .sidebar
            .show_section(SidebarSection::ApiClient),
        AiWorkspacePanel::Sync => state
            .session
            .sidebar
            .show_section(SidebarSection::CloudSync),
        AiWorkspacePanel::Ai => state.features.ai_panel_open = true,
        AiWorkspacePanel::Monitor => state
            .features
            .monitor
            .update(cx, |monitor, _| monitor.set_open(true)),
        AiWorkspacePanel::Sftp => state.ui.window_requests.push_open_sftp_panel(),
        AiWorkspacePanel::Forwards => state.ui.window_requests.push_open_forwards_panel(),
    }
    Ok(format!("Opened panel: {}", panel_label(panel)))
}

fn panel_label(panel: AiWorkspacePanel) -> &'static str {
    match panel {
        AiWorkspacePanel::Sessions => "sessions",
        AiWorkspacePanel::Containers => "containers",
        AiWorkspacePanel::Git => "git",
        AiWorkspacePanel::Api => "api",
        AiWorkspacePanel::Sync => "sync",
        AiWorkspacePanel::Ai => "ai",
        AiWorkspacePanel::Monitor => "monitor",
        AiWorkspacePanel::Sftp => "sftp",
        AiWorkspacePanel::Forwards => "forwards",
    }
}

fn list_sftp_transfers(state: &AppState, tab_id: TabId, cx: &App) -> Result<String, String> {
    let view = state
        .sftp_view(tab_id)
        .ok_or_else(|| format!("No SFTP queue for tab {tab_id}"))?;
    let panel = view.read(cx);
    let total = panel.state().queue.tasks.len();
    let transfers = panel.transfer_queue_entries(MAX_AI_TRANSFER_ROWS);
    serde_json::to_string_pretty(&json!({
        "tab_id": tab_id.to_string(),
        "total": total,
        "returned": transfers.len(),
        "truncated": total > transfers.len(),
        "transfers": transfers,
    }))
    .map_err(|error| format!("Failed to serialize SFTP transfer queue: {error}"))
}
