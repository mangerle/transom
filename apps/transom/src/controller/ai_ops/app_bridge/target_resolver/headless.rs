//! AI 工具使用的后台静默 SSH 建连。
//!
//! 设计原理（Why）：模型工具可能在用户没有打开终端标签页时访问已保存会话。
//! 这里统一加载目录、后台读取 Keyring、建立 SSH 连接并写入有界缓存；交互式密码
//! 输入不会阻塞控制平面，无法静默取得凭据时返回可操作的明确错误。

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use transom_ai::ToolError;
use transom_core::{
    AuthMethod, Connection, ConnectionSecrets, KnownHostsStore, OutboundProxy, SecretKey,
    SecretKind, SecretStore, Session, SessionId, SessionStore, SshConnection,
};
use transom_net::{PasswordPrompter, SshRemote, SshRemoteConnectParams, connect_ssh_remote};

use crate::controller::ai_ops::control::AiHeadlessRemoteCache;

/// 后台静默建连所需的控制平面依赖上下文。
#[derive(Clone)]
pub(in crate::controller) struct HeadlessConnectContext {
    pub(in crate::controller) session_store: Arc<dyn SessionStore>,
    pub(in crate::controller) secret_store: Arc<dyn SecretStore>,
    pub(in crate::controller) known_hosts: Arc<dyn KnownHostsStore>,
    pub(in crate::controller) headless_remotes: Arc<AiHeadlessRemoteCache>,
    pub(in crate::controller) cancel: CancellationToken,
}

/// 按 `session_id` 从目录读取配置并后台静默建连 SSH（不打开前端终端标签页）。
pub(in crate::controller) async fn connect_headless_by_session_id(
    ctx: HeadlessConnectContext,
    session_id: SessionId,
    host_label: &str,
    timeout_secs: u64,
) -> Result<SshRemote, ToolError> {
    if let Some(cached) = ctx.headless_remotes.get(&session_id) {
        return Ok(cached);
    }
    let store = ctx.session_store.clone();
    let label = host_label.to_owned();
    let (session, ssh) =
        tokio::task::spawn_blocking(move || -> Result<(Session, SshConnection), ToolError> {
            let catalog = store.load().map_err(|error| ToolError::ExecutionFailed {
                tool: "target_resolver",
                reason: error.to_string(),
            })?;
            let found = catalog
                .sessions
                .into_iter()
                .find(|session| session.id == session_id)
                .ok_or_else(|| ToolError::InvalidArguments {
                    tool: "target_resolver",
                    reason: format!("未找到已保存会话「{label}」({session_id})"),
                })?;
            match &found.connection {
                Connection::Ssh(ssh) => Ok((found.clone(), ssh.clone())),
                _ => Err(ToolError::InvalidArguments {
                    tool: "target_resolver",
                    reason: format!("会话「{label}」不是 SSH 连接，无法用于后台远程执行"),
                }),
            }
        })
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: error.to_string(),
        })??;
    connect_headless_ssh_session(ctx, &session, &ssh, host_label, timeout_secs).await
}

/// 建立并缓存不绑定 UI 标签页的后台 SSH 连接。
pub(in crate::controller) async fn connect_headless_ssh_session(
    ctx: HeadlessConnectContext,
    session: &Session,
    ssh: &SshConnection,
    label: &str,
    timeout_secs: u64,
) -> Result<SshRemote, ToolError> {
    if let Some(cached) = ctx.headless_remotes.get(&session.id) {
        return Ok(cached);
    }
    let secret_store = ctx.secret_store.clone();
    let owner = session.secret_owner();
    let auth = ssh.auth.clone();
    let credentials = tokio::task::spawn_blocking(move || {
        let mut credentials = ConnectionSecrets::default();
        match auth {
            AuthMethod::Password { .. } => {
                if let Ok(Some(password)) =
                    secret_store.get(&SecretKey::new(owner, SecretKind::Password))
                {
                    credentials.password = Some(password);
                }
            }
            AuthMethod::PrivateKey {
                save_passphrase: true,
                ..
            } => {
                if let Ok(Some(passphrase)) =
                    secret_store.get(&SecretKey::new(owner, SecretKind::KeyPassphrase))
                {
                    credentials.key_passphrase = Some(passphrase);
                }
            }
            _ => {}
        }
        credentials
    })
    .await
    .map_err(|error| ToolError::ExecutionFailed {
        tool: "target_resolver",
        reason: error.to_string(),
    })?;

    let prompter = Arc::new(PasswordPrompter::new(
        credentials
            .password
            .as_deref()
            .map(String::as_str)
            .unwrap_or_default(),
    ));
    let params = SshRemoteConnectParams {
        connection: ssh,
        jumps: &[],
        credentials,
        prompter,
        known_hosts: ctx.known_hosts.clone(),
        proxy: OutboundProxy::default(),
        allow_sha1_publickey_auth: true,
    };
    let wait_secs = timeout_secs.clamp(10, 60);
    let remote = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
        result = tokio::time::timeout(Duration::from_secs(wait_secs), connect_ssh_remote(params)) => {
            result.map_err(|_| ToolError::ExecutionFailed {
                tool: "target_resolver",
                reason: format!("后台静默连接「{label}」超时（{wait_secs}s），请检查网络连通性"),
            })?
            .map_err(|error| ToolError::ExecutionFailed {
                tool: "target_resolver",
                reason: format!("后台静默连接「{label}」失败（如需交互式输入密码，请先手动打开该会话或授权打开标签页）: {error}"),
            })?
        }
    };

    ctx.headless_remotes.insert(session.id, remote.clone());
    Ok(remote)
}
