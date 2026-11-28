//! AI 控制平面请求 UI 执行的强类型动作。
//!
//! 设计原理（Why）：UI 只执行必须依赖窗口、终端实体或界面状态的意图；动作以枚举传递，
//! 避免控制平面与 GPUI 之间通过 `domain/action/args_json` 字符串协议发生字段漂移。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::TabId;
use crate::model::catalog::SessionCatalog;
use crate::model::settings::{AppSettings, SplitAxis, SyncSettings};

/// AI 助手可请求 UI 执行的工作区动作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AiWorkspaceAction {
    ListTabs,
    ConnectSession {
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
    },
    OpenLocalTerminal {
        #[serde(default)]
        cwd: Option<PathBuf>,
    },
    SwitchTab {
        tab_id: TabId,
    },
    CloseTab {
        tab_id: TabId,
    },
    SplitPane {
        #[serde(default)]
        axis: Option<SplitAxis>,
    },
    OpenPanel {
        #[serde(default)]
        panel: Option<AiWorkspacePanel>,
    },
    SendTerminalInput {
        #[serde(default)]
        tab_id: Option<TabId>,
        input: String,
    },
}

/// 工作区侧栏或功能面板标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiWorkspacePanel {
    Sessions,
    Containers,
    Git,
    Api,
    Sync,
    Ai,
    Monitor,
    Sftp,
    Forwards,
}

/// 控制平面请求 UI 执行的强类型软件动作。
#[derive(Debug, Clone)]
pub enum AiUiActionRequest {
    ReloadCatalog { catalog: Box<SessionCatalog> },
    ReloadSettings { settings: Box<AppSettings> },
    SyncPush { settings: Box<SyncSettings> },
    SyncPull { settings: Box<SyncSettings> },
    Workspace(AiWorkspaceAction),
    SetHostSampling { enabled: bool },
    ListSftpTransfers { tab_id: TabId },
    CancelSftpTransfer { tab_id: TabId, transfer_id: String },
    OpenContainerExecTerminal,
}

impl AiUiActionRequest {
    /// 返回用于错误与日志定位的动作类别。
    pub fn label(&self) -> &'static str {
        match self {
            Self::ReloadCatalog { .. } => "reload_catalog",
            Self::ReloadSettings { .. } => "reload_settings",
            Self::SyncPush { .. } => "sync_push",
            Self::SyncPull { .. } => "sync_pull",
            Self::Workspace(action) => match action {
                AiWorkspaceAction::ListTabs => "workspace_list_tabs",
                AiWorkspaceAction::ConnectSession { .. } => "workspace_connect_session",
                AiWorkspaceAction::OpenLocalTerminal { .. } => "workspace_open_local_terminal",
                AiWorkspaceAction::SwitchTab { .. } => "workspace_switch_tab",
                AiWorkspaceAction::CloseTab { .. } => "workspace_close_tab",
                AiWorkspaceAction::SplitPane { .. } => "workspace_split_pane",
                AiWorkspaceAction::OpenPanel { .. } => "workspace_open_panel",
                AiWorkspaceAction::SendTerminalInput { .. } => "workspace_send_terminal_input",
            },
            Self::SetHostSampling { .. } => "set_host_sampling",
            Self::ListSftpTransfers { .. } => "list_sftp_transfers",
            Self::CancelSftpTransfer { .. } => "cancel_sftp_transfer",
            Self::OpenContainerExecTerminal => "open_container_exec_terminal",
        }
    }
}
