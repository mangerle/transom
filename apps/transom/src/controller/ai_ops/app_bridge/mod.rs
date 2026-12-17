//! 控制平面软件操作统一桥接层（覆盖 10 大软件领域）。

mod api_client;
mod container_deploy;
mod dev;
mod file_io;
pub(in crate::controller) mod forward_ops;
pub(in crate::controller::ai_ops) mod local_ops;
mod memory;
mod sessions;
mod system;
mod target_ops;
mod target_resolver;
mod workspace;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
pub(in crate::controller) use forward_ops::{ForwardOpsRequest, ForwardOpsResponse};
pub(super) use memory::{StoreKnowledgeBridge, StoreMemoryBridge, StoreSkillLoader};
use parking_lot::Mutex;
use serde_json::Value;
pub(in crate::controller) use target_resolver::{
    ControllerTargetResolver, HeadlessConnectContext, connect_headless_by_session_id,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AppActionBridge, AppBridgeDomain, RemoteExecutor as _, SessionScope, ToolError, ToolIoContext,
};
use transom_api::{ApiHttpService, ApiProjectStore};
use transom_core::{
    AiAppEvent, AiPanelCapability, AiUiActionRequest, AppEvent, BackupService, ConnectionId,
    GitProjectStore, KnownHostsStore, SecretStore, SessionId, SessionStore, SettingsStore, TabId,
};

use transom_git::GitConfig;
use transom_net::SshRemote;
use transom_platform::system::ProcessSampler;
use transom_store::AiStore;

use crate::controller::ai_ops::{AiConfigService, AiRunResources};
use uuid::Uuid;

use super::super::state::{ControllerCtx, ControllerState};

/// 解析可选端口参数；缺省返回 `None`，存在但非整数或超出 `u16` 时明确报错。
pub(super) fn optional_port(
    args: &Value,
    key: &str,
    tool: &'static str,
) -> Result<Option<u16>, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    let raw = value.as_u64().ok_or_else(|| ToolError::InvalidArguments {
        tool,
        reason: format!("参数 {key} 必须是整数端口号"),
    })?;
    u16::try_from(raw)
        .map(Some)
        .map_err(|_| ToolError::InvalidArguments {
            tool,
            reason: format!("参数 {key} 超出有效端口范围 0..=65535: {raw}"),
        })
}

/// 解析带默认值的端口参数。
pub(super) fn port_or(
    args: &Value,
    key: &str,
    tool: &'static str,
    default: u16,
) -> Result<u16, ToolError> {
    Ok(optional_port(args, key, tool)?.unwrap_or(default))
}

/// 解析带默认值的 `u32` 参数，拒绝负数和浮点数。
pub(super) fn u32_or(
    args: &Value,
    key: &str,
    tool: &'static str,
    default: u32,
) -> Result<u32, ToolError> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    let raw = value.as_u64().ok_or_else(|| ToolError::InvalidArguments {
        tool,
        reason: format!("参数 {key} 必须是非负整数"),
    })?;
    u32::try_from(raw).map_err(|_| ToolError::InvalidArguments {
        tool,
        reason: format!("参数 {key} 超出 u32 范围: {raw}"),
    })
}

/// 持久化成功后的界面快照同步。
///
/// 数据已经落盘，刷新失败不能把原操作伪装成失败并诱发重复写入；但也不能静默
/// 忽略，因此统一记录包含领域与动作的告警，由后续界面刷新或重连自愈。
pub(super) async fn sync_ui_after_persist(
    bridge: &ControllerAppActionBridge,
    context: &'static str,
    action: AiUiActionRequest,
) {
    if let Err(err) = bridge.request_ui_action(action).await {
        log::warn!("AI 软件操作已持久化，但通知界面刷新失败（上下文: {context}）: {err}");
    }
}

/// 桥接层依赖组合根，按能力域隔离存储、项目服务、运行时与当前目标。
#[derive(Clone)]
pub(in crate::controller) struct AppBridgeDeps {
    pub(in crate::controller) stores: AppBridgeStores,
    pub(in crate::controller) projects: AppBridgeProjects,
    pub(in crate::controller) runtime: AppBridgeRuntime,
    pub(in crate::controller) target: AppBridgeTarget,
}

/// 持久化与凭证服务集合。
#[derive(Clone)]
pub(in crate::controller) struct AppBridgeStores {
    pub(in crate::controller) known_hosts: Arc<dyn KnownHostsStore>,
    pub(in crate::controller) secret_store: Arc<dyn SecretStore>,
    pub(in crate::controller) session_store: Arc<dyn SessionStore>,
    pub(in crate::controller) settings_store: Arc<dyn SettingsStore>,
    pub(in crate::controller) backup: Arc<dyn BackupService>,
    pub(in crate::controller) ai_store: Arc<AiStore>,
    pub(in crate::controller) ai_config: Arc<AiConfigService>,
}

/// Git/API 项目目录服务集合。
#[derive(Clone)]
pub(in crate::controller) struct AppBridgeProjects {
    pub(in crate::controller) git_projects: Arc<dyn GitProjectStore>,
    pub(in crate::controller) api_projects: Arc<dyn ApiProjectStore>,
    pub(in crate::controller) api_http: ApiHttpService,
    pub(in crate::controller) git_config: Arc<parking_lot::RwLock<GitConfig>>,
}

/// 执行期事件、取消、任务与本地采样依赖。
#[derive(Clone)]
pub(in crate::controller) struct AppBridgeRuntime {
    pub(in crate::controller) local_processes: Arc<Mutex<ProcessSampler>>,
    pub(in crate::controller) event_tx: flume::Sender<AppEvent>,
    pub(in crate::controller) internal_tx: flume::Sender<crate::controller::Internal>,
    pub(in crate::controller) run_resources: AiRunResources,
    pub(in crate::controller) owner_run_id: Option<String>,
    pub(in crate::controller) command_timeout: Duration,
    pub(in crate::controller) cancel: CancellationToken,
    pub(in crate::controller) tasks:
        Arc<crate::controller::ai_ops::task_runner::ManagedTaskRegistry>,
}

/// 当前工具调用绑定的标签、连接与对话上下文。
#[derive(Clone)]
pub(in crate::controller) struct AppBridgeTarget {
    /// 本次运行的目标作用域，决定未显式传入 target 时的默认路由。
    pub(in crate::controller) scope: SessionScope,
    pub(in crate::controller) active_tab_id: Option<TabId>,
    pub(in crate::controller) active_connection_id: Option<ConnectionId>,
    pub(in crate::controller) active_session_id: Option<SessionId>,
    pub(in crate::controller) active_remote: Option<SshRemote>,
    pub(in crate::controller) active_sftp: Option<transom_net::SftpClient>,
    pub(in crate::controller) conversation_id: Option<String>,
    /// 当前工具调用归属的会话长期目标 ID。
    pub(in crate::controller) goal_id: Option<String>,
    /// 会话级面板扩展能力白名单；None 表示允许全部内置能力。
    pub(in crate::controller) allowed_capabilities: Option<Vec<AiPanelCapability>>,
    /// 会话级技能白名单；None 表示继承全局启用技能。
    pub(in crate::controller) allowed_skills: Option<Vec<String>>,
    pub(in crate::controller) current_turn_entry_id: Arc<parking_lot::RwLock<Option<String>>>,
    pub(in crate::controller) headless_remotes:
        crate::controller::ai_ops::control::AiHeadlessRemoteMap,
}

impl AppBridgeDeps {
    pub(in crate::controller) fn from_controller(
        state: &ControllerState,
        ctx: &ControllerCtx,
        active_tab_id: Option<TabId>,
        command_timeout: Duration,
        cancel: CancellationToken,
    ) -> Self {
        let active_sftp = active_tab_id
            .and_then(|tid| state.sessions.get(&tid))
            .and_then(|managed| managed.sftp_client.clone());
        let active_remote = active_tab_id
            .and_then(|tid| state.sessions.get(&tid))
            .and_then(|managed| managed.remote.clone());
        Self {
            stores: AppBridgeStores {
                known_hosts: ctx.known_hosts.clone(),
                secret_store: ctx.secret_store.clone(),
                session_store: ctx.session_store.clone(),
                settings_store: ctx.settings_store.clone(),
                backup: ctx.backup.clone(),
                ai_store: ctx.ai_store.clone(),
                ai_config: ctx.ai_config.clone(),
            },
            projects: AppBridgeProjects {
                git_projects: ctx.git_projects.clone(),
                api_projects: ctx.api_projects.clone(),
                api_http: ctx.api_http.clone(),
                git_config: ctx.git_config.clone(),
            },
            runtime: AppBridgeRuntime {
                local_processes: ctx.local_processes.clone(),
                event_tx: ctx.event_tx.clone(),
                internal_tx: ctx.internal_tx.clone(),
                run_resources: state.ai.run_resources.clone(),
                owner_run_id: None,
                command_timeout,
                cancel,
                tasks: state.ai.managed_tasks.clone(),
            },
            target: AppBridgeTarget {
                scope: SessionScope::Global,
                active_tab_id,
                active_connection_id: None,
                active_session_id: None,
                active_remote,
                active_sftp,
                conversation_id: None,
                goal_id: None,
                allowed_capabilities: None,
                allowed_skills: None,
                current_turn_entry_id: Arc::new(parking_lot::RwLock::new(None)),
                headless_remotes: state.ai.headless_remotes.clone(),
            },
        }
    }

    /// 替换运行时取消令牌，供派生运行或子 Agent 隔离生命周期。
    pub(in crate::controller) fn set_cancel(&mut self, cancel: CancellationToken) {
        self.runtime.cancel = cancel;
    }

    /// 绑定当前工具动作所属运行，使反向 UI 请求随运行结束统一清理。
    pub(in crate::controller) fn set_owner_run_id(&mut self, owner_run_id: String) {
        self.runtime.owner_run_id = Some(owner_run_id);
    }

    /// 构造远端 I/O 的统一超时与取消上下文。
    pub(in crate::controller) fn io_context(&self) -> ToolIoContext {
        ToolIoContext::new(self.runtime.command_timeout, self.runtime.cancel.clone())
    }
}

/// 面向内置 AI 与外部 ACP（MCP）的统一软件操作桥接器。
pub(in crate::controller) struct ControllerAppActionBridge {
    deps: AppBridgeDeps,
}

impl ControllerAppActionBridge {
    pub(in crate::controller) fn new(deps: AppBridgeDeps) -> Self {
        Self { deps }
    }

    pub(super) fn io_context(&self) -> ToolIoContext {
        self.deps.io_context()
    }

    /// 向 GPUI 界面派发同步动作并等待其通过 `RespondAppAction` 回传结果。
    pub(super) async fn request_ui_action(
        &self,
        action: AiUiActionRequest,
    ) -> Result<String, ToolError> {
        let action_label = action.label();
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.deps.runtime.run_resources.register_app_action_request(
            self.deps.runtime.owner_run_id.as_deref(),
            request_id.clone(),
            tx,
        );

        let evt = AppEvent::Ai(Box::new(AiAppEvent::AppActionRequested {
            request_id: request_id.clone(),
            action,
        }));
        if self.deps.runtime.event_tx.send_async(evt).await.is_err() {
            self.deps
                .runtime
                .run_resources
                .take_app_action_request(&request_id);
            return Err(ToolError::ExecutionFailed {
                tool: action_label,
                reason: "界面事件通道已关闭".to_owned(),
            });
        }

        match tokio::time::timeout(Duration::from_secs(10), rx).await {
            Ok(Ok(Ok(out))) => Ok(out),
            Ok(Ok(Err(reason))) => Err(ToolError::ExecutionFailed {
                tool: action_label,
                reason,
            }),
            Ok(Err(_)) => {
                self.deps
                    .runtime
                    .run_resources
                    .take_app_action_request(&request_id);
                Err(ToolError::ExecutionFailed {
                    tool: action_label,
                    reason: "界面未能返回操作结果".to_owned(),
                })
            }
            Err(_) => {
                self.deps
                    .runtime
                    .run_resources
                    .take_app_action_request(&request_id);
                Err(ToolError::ExecutionTimeout { timeout_secs: 10 })
            }
        }
    }
}

/// 在解析后的远端目标上执行 Hook Shell 命令，确保 Hook 与工具调用绑定同一主机。
pub(in crate::controller) async fn run_hook_remote_command(
    deps: &AppBridgeDeps,
    target: &str,
    command: &str,
    timeout: Duration,
    cancel: CancellationToken,
) -> Result<transom_ai::ExecCommandResult, transom_ai::ToolError> {
    let bridge = ControllerAppActionBridge::new(deps.clone());
    let timeout_secs = timeout.as_secs().max(1);
    let session =
        target_resolver::resolve_or_connect_target(&bridge, Some(target), timeout_secs).await?;
    let exec = super::bridge::SshRemoteExecutor {
        remote: session.remote.clone(),
        tasks: Some(deps.runtime.tasks.clone()),
        host_label: session.meta.host_name.clone(),
    };
    exec.exec(command, timeout, cancel).await
}

#[async_trait]
impl AppActionBridge for ControllerAppActionBridge {
    async fn invoke(
        &self,
        domain: AppBridgeDomain,
        action: &str,
        args: Value,
    ) -> Result<String, ToolError> {
        if let Some(allowed) = self.deps.target.allowed_capabilities.as_deref() {
            let capability = domain.capability();
            if !allowed.contains(&capability) {
                return Err(ToolError::ExecutionFailed {
                    tool: domain.as_str(),
                    reason: format!(
                        "当前会话的扩展能力白名单未允许 `{}` 操作",
                        capability.as_str()
                    ),
                });
            }
        }
        match domain {
            AppBridgeDomain::SessionCatalog => sessions::handle(self, action, &args).await,
            AppBridgeDomain::WorkspaceControl => {
                workspace::handle_workspace(self, action, &args).await
            }
            AppBridgeDomain::HostMonitor => workspace::handle_monitor(self, action, &args).await,
            AppBridgeDomain::PortForwardOps => workspace::handle_forward(self, action, &args).await,
            AppBridgeDomain::SftpTransfer => {
                system::handle_sftp_transfer(self, action, &args).await
            }
            AppBridgeDomain::ContainerWorkspace => dev::handle_container(self, action, &args).await,
            AppBridgeDomain::GitWorkspace => dev::handle_git(self, action, &args).await,
            AppBridgeDomain::ApiClient => api_client::handle_api_client(self, action, &args).await,
            AppBridgeDomain::AppSettingsOps => system::handle_settings(self, action, &args).await,
            AppBridgeDomain::AiMemorySkills => {
                memory::handle_memory_skills(self, action, &args).await
            }
            AppBridgeDomain::RemoteExec => target_ops::handle_remote_exec(self, &args).await,
            AppBridgeDomain::RemoteFs => target_ops::handle_remote_fs(self, action, &args).await,
            AppBridgeDomain::TransferFile => {
                target_ops::handle_transfer_file(self, action, &args).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{optional_port, port_or, u32_or};
    use transom_ai::ToolError;

    #[test]
    fn port_arguments_fail_closed_outside_u16_range() {
        let valid = json!({ "port": 2222 });
        assert_eq!(
            optional_port(&valid, "port", "session_catalog").expect("合法端口应解析成功"),
            Some(2222)
        );
        assert_eq!(
            port_or(&json!({}), "port", "session_catalog", 22).expect("缺省端口应回退"),
            22
        );

        let invalid = json!({ "port": 65_536 });
        assert!(matches!(
            optional_port(&invalid, "port", "session_catalog"),
            Err(ToolError::InvalidArguments { .. })
        ));
    }

    #[test]
    fn integer_arguments_reject_u32_overflow() {
        assert!(matches!(
            u32_or(&json!({ "port": u64::MAX }), "port", "session_catalog", 1),
            Err(ToolError::InvalidArguments { .. })
        ));
    }
}
