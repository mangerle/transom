//! 统一目标路由（`target_resolver`）：按 `target` 区分本机（`"local"`）、已连接会话或自动触发连接。

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::oneshot;
use transom_ai::{ResolvedToolTarget, SessionScope, ToolError, ToolTargetResolver};
use transom_core::{AiHostTargetDto, Connection, Session, SessionCatalog, SshConnection, TabId};

use super::{AppBridgeDeps, ControllerAppActionBridge};
use crate::controller::Internal;
use crate::controller::ai_ops::mcp_bridge::{McpControllerSnapshot, McpLiveSession};

const TARGET_RESOLUTION_TIMEOUT: Duration = Duration::from_secs(5);

mod headless;
mod path;

pub(in crate::controller) use headless::{
    HeadlessConnectContext, connect_headless_by_session_id, connect_headless_ssh_session,
};
pub(super) use path::{ensure_remote_dir, ensure_sftp, guard_readonly, shell_quote};

/// 控制平面目标解析器：只读取当前会话与保存目录的元数据，不在审批前建立连接。
pub(in crate::controller) struct ControllerTargetResolver {
    deps: AppBridgeDeps,
}

impl ControllerTargetResolver {
    pub(in crate::controller) fn new(deps: AppBridgeDeps) -> Self {
        Self { deps }
    }
}

#[async_trait]
impl ToolTargetResolver for ControllerTargetResolver {
    async fn resolve_remote_target(&self, target: &str) -> Result<ResolvedToolTarget, ToolError> {
        let wanted = target.trim();
        if wanted.is_empty() {
            return Err(ToolError::InvalidArguments {
                tool: "target_resolver",
                reason: "目标名称不能为空".to_owned(),
            });
        }

        let bridge = ControllerAppActionBridge::new(self.deps.clone());
        let snapshot = fetch_snapshot(&bridge).await?;
        if let Some(live) = find_live_session(&snapshot.sessions, wanted) {
            return Ok(ResolvedToolTarget::new(
                Some(live.meta.session_id.to_string()),
                live.meta.host_name,
                live.meta.protection,
            ));
        }

        let store = self.deps.stores.session_store.clone();
        let wanted_owned = wanted.to_owned();
        let (session, ssh) = tokio::task::spawn_blocking(move || {
            let catalog = store.load().map_err(|error| ToolError::ExecutionFailed {
                tool: "target_resolver",
                reason: error.to_string(),
            })?;
            find_saved_ssh_target(&catalog, &wanted_owned)
        })
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: error.to_string(),
        })??;

        Ok(ResolvedToolTarget::new(
            Some(session.id.to_string()),
            session.name,
            ssh.protection,
        ))
    }
}

/// 判断工具参数是否明确指向本机执行（`target = "local"`，忽略大小写）。
pub(super) fn is_local_target(args: &Value) -> bool {
    args["target"]
        .as_str()
        .map(str::trim)
        .is_some_and(|s| s.eq_ignore_ascii_case("local"))
}

/// 判断本次工具调用是否应沿用本地终端的默认目标。
///
/// 显式 `target = "local"` 在所有作用域都优先本机；只有在 `Local` 作用域下，
/// 省略 `target` 或传入 `target = "active"` 才默认落到本机。显式远端目标始终
/// 保留，确保跟随本地终端时仍可跨主机协同。
pub(super) fn uses_local_default_target(args: &Value, scope: &SessionScope) -> bool {
    if is_local_target(args) {
        return true;
    }
    if !matches!(scope, SessionScope::Local) {
        return false;
    }
    match args["target"]
        .as_str()
        .map(str::trim)
        .filter(|target| !target.is_empty())
    {
        Some(target) => target.eq_ignore_ascii_case("active"),
        None => args["session_id"]
            .as_str()
            .map(str::trim)
            .filter(|session_id| !session_id.is_empty())
            .is_none(),
    }
}

/// 从 `target`（或兼容字段 `session_id`）提取远端目标字符串。
pub(super) fn extract_remote_target(args: &Value) -> Option<&str> {
    args["target"]
        .as_str()
        .or_else(|| args["session_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local"))
}

/// 按名称、`session_id` 或主机地址解析已连接会话；未连接时自动触发连接并等待就绪。
pub(super) async fn resolve_or_connect_target(
    bridge: &ControllerAppActionBridge,
    target: Option<&str>,
    timeout_secs: u64,
) -> Result<McpLiveSession, ToolError> {
    let snap = fetch_snapshot(bridge).await?;
    let wanted = target.map(str::trim).filter(|s| !s.is_empty());

    if wanted.is_none() || wanted == Some("active") {
        if let Some(tid) = bridge.deps.target.active_tab_id
            && let Some(found) = snap.sessions.into_iter().find(|s| s.meta.tab_id == tid)
        {
            return Ok(found);
        }
        let reason = if matches!(bridge.deps.target.scope, SessionScope::Local) {
            "当前跟随本地终端；该操作需要显式传入远端 target 或 session_id".to_owned()
        } else {
            "未指定目标服务器 target 且当前没有活动的已连接 SSH 标签页；请传入 target=\"local\" 操作本机，或传入服务器名（可先调用 session_catalog(action=\"list\") 查看）".to_owned()
        };
        return Err(ToolError::InvalidArguments {
            tool: "target_resolver",
            reason,
        });
    }

    let wanted_str = wanted.unwrap_or("");
    if let Some(live) = find_live_session(&snap.sessions, wanted_str) {
        return Ok(live);
    }

    let store = bridge.deps.stores.session_store.clone();
    let wanted_owned = wanted_str.to_owned();
    let (session, ssh) = tokio::task::spawn_blocking(move || -> Result<(Session, SshConnection), ToolError> {
        let catalog = store.load().map_err(|e| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: e.to_string(),
        })?;
        let ssh_sessions: Vec<_> = catalog
            .sessions
            .iter()
            .filter_map(|s| match &s.connection {
                Connection::Ssh(ssh) => Some((s, ssh)),
                _ => None,
            })
            .collect();

        if let Some((s, ssh)) = ssh_sessions
            .iter()
            .find(|(s, _)| s.id.to_string() == wanted_owned || s.name == wanted_owned)
        {
            return Ok(((*s).clone(), (*ssh).clone()));
        }
        let ci_matches: Vec<_> = ssh_sessions
            .iter()
            .filter(|(s, ssh)| {
                s.name.eq_ignore_ascii_case(&wanted_owned)
                    || ssh.host.eq_ignore_ascii_case(&wanted_owned)
            })
            .collect();
        match ci_matches.len() {
            1 => Ok((ci_matches[0].0.clone(), ci_matches[0].1.clone())),
            0 => Err(ToolError::InvalidArguments {
                tool: "target_resolver",
                reason: format!(
                    "未找到名为「{wanted_owned}」的已保存 SSH 会话，请先调用 session_catalog(action=\"list\") 确认名称或 session_id"
                ),
            }),
            _ => Err(ToolError::InvalidArguments {
                tool: "target_resolver",
                reason: format!(
                    "目标「{wanted_owned}」匹配到多个已保存 SSH 会话，请改用精确名称或 session_id"
                ),
            }),
        }
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "target_resolver",
        reason: e.to_string(),
    })??;

    let meta = AiHostTargetDto {
        tab_id: TabId::new(),
        session_id: session.id,
        host_name: session.name.clone(),
        login: format!("{}@{}:{}", ssh.username, ssh.host, ssh.port),
        platform: "linux".to_owned(),
        protection: ssh.protection,
    };
    if let Some(cached) = bridge.deps.target.headless_remotes.get(&session.id) {
        return Ok(McpLiveSession {
            meta,
            connection_id: None,
            remote: cached,
            sftp: None,
        });
    }

    let remote = connect_headless_ssh_session(
        HeadlessConnectContext {
            session_store: bridge.deps.stores.session_store.clone(),
            secret_store: bridge.deps.stores.secret_store.clone(),
            known_hosts: bridge.deps.stores.known_hosts.clone(),
            headless_remotes: bridge.deps.target.headless_remotes.clone(),
            cancel: bridge.deps.runtime.cancel.clone(),
        },
        &session,
        &ssh,
        wanted_str,
        timeout_secs,
    )
    .await?;
    Ok(McpLiveSession {
        meta,
        connection_id: None,
        remote,
        sftp: None,
    })
}

fn find_saved_ssh_target(
    catalog: &SessionCatalog,
    wanted: &str,
) -> Result<(Session, SshConnection), ToolError> {
    let ssh_sessions: Vec<_> = catalog
        .sessions
        .iter()
        .filter_map(|session| match &session.connection {
            Connection::Ssh(ssh) => Some((session, ssh)),
            _ => None,
        })
        .collect();

    if let Some((session, ssh)) = ssh_sessions
        .iter()
        .find(|(session, _)| session.id.to_string() == wanted || session.name == wanted)
    {
        return Ok(((*session).clone(), (*ssh).clone()));
    }
    let ci_matches: Vec<_> = ssh_sessions
        .iter()
        .filter(|(session, ssh)| {
            session.name.eq_ignore_ascii_case(wanted) || ssh.host.eq_ignore_ascii_case(wanted)
        })
        .collect();
    match ci_matches.len() {
        1 => Ok((ci_matches[0].0.clone(), ci_matches[0].1.clone())),
        0 => Err(ToolError::InvalidArguments {
            tool: "target_resolver",
            reason: format!(
                "未找到名为「{wanted}」的已保存 SSH 会话，请先调用 session_catalog(action=\"list\") 确认名称或 session_id"
            ),
        }),
        _ => Err(ToolError::InvalidArguments {
            tool: "target_resolver",
            reason: format!(
                "目标「{wanted}」匹配到多个已保存 SSH 会话，请改用精确名称或 session_id"
            ),
        }),
    }
}

fn find_live_session(sessions: &[McpLiveSession], wanted: &str) -> Option<McpLiveSession> {
    sessions
        .iter()
        .find(|s| s.meta.session_id.to_string() == wanted || s.meta.host_name == wanted)
        .or_else(|| {
            sessions
                .iter()
                .find(|s| s.meta.host_name.eq_ignore_ascii_case(wanted))
        })
        .cloned()
}

async fn fetch_snapshot(
    bridge: &ControllerAppActionBridge,
) -> Result<McpControllerSnapshot, ToolError> {
    tokio::time::timeout(TARGET_RESOLUTION_TIMEOUT, async {
        let (tx, rx) = oneshot::channel();
        bridge
            .deps
            .runtime
            .internal_tx
            .send_async(Internal::McpSnapshot(tx))
            .await
            .map_err(|_| ToolError::ExecutionFailed {
                tool: "target_resolver",
                reason: "Transom 控制平面未就绪".to_owned(),
            })?;
        rx.await.map_err(|_| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: "获取控制平面会话快照失败".to_owned(),
        })
    })
    .await
    .map_err(|_| ToolError::ExecutionTimeout {
        timeout_secs: TARGET_RESOLUTION_TIMEOUT.as_secs(),
    })?
}

#[cfg(test)]
mod tests {
    use transom_core::{Connection, HostProtection, Session, SessionCatalog, SshConnection};

    use super::{find_saved_ssh_target, uses_local_default_target};
    use transom_ai::SessionScope;

    fn catalog_with(hosts: &[(&str, &str, HostProtection)]) -> SessionCatalog {
        let sessions = hosts
            .iter()
            .map(|(name, host, protection)| {
                let mut ssh = SshConnection::new(*host, "ops");
                ssh.protection = *protection;
                Session::new(*name, Connection::Ssh(ssh))
            })
            .collect();
        SessionCatalog {
            sessions,
            ..SessionCatalog::default()
        }
    }

    #[test]
    fn resolves_saved_target_by_name_and_preserves_protection() {
        let catalog = catalog_with(&[("prod-01", "10.0.0.1", HostProtection::Production)]);
        let (session, ssh) = find_saved_ssh_target(&catalog, "prod-01").expect("目标应解析成功");
        assert_eq!(session.name, "prod-01");
        assert_eq!(ssh.protection, HostProtection::Production);
    }

    #[test]
    fn resolves_saved_target_case_insensitively_by_host() {
        let catalog = catalog_with(&[("生产门户", "Prod.Example.COM", HostProtection::ReadOnly)]);
        let (session, ssh) =
            find_saved_ssh_target(&catalog, "prod.example.com").expect("主机名应大小写不敏感");
        assert_eq!(session.name, "生产门户");
        assert_eq!(ssh.protection, HostProtection::ReadOnly);
    }

    #[test]
    fn rejects_ambiguous_saved_targets() {
        let catalog = catalog_with(&[
            ("api-a", "same.example.com", HostProtection::Normal),
            ("api-b", "same.example.com", HostProtection::Production),
        ]);
        let error = find_saved_ssh_target(&catalog, "same.example.com")
            .expect_err("重复主机必须要求精确目标");
        assert!(error.to_string().contains("多个"));
    }

    #[test]
    fn local_scope_defaults_only_when_remote_target_is_absent() {
        let local = SessionScope::Local;
        assert!(uses_local_default_target(&serde_json::json!({}), &local));
        assert!(uses_local_default_target(
            &serde_json::json!({ "target": "active" }),
            &local
        ));
        assert!(!uses_local_default_target(
            &serde_json::json!({ "target": "prod-01" }),
            &local
        ));
        assert!(!uses_local_default_target(
            &serde_json::json!({ "session_id": "saved-session" }),
            &local
        ));
    }

    #[test]
    fn explicit_local_target_wins_outside_local_scope() {
        assert!(uses_local_default_target(
            &serde_json::json!({ "target": "local" }),
            &SessionScope::Global
        ));
        assert!(!uses_local_default_target(
            &serde_json::json!({}),
            &SessionScope::Global
        ));
    }
}
