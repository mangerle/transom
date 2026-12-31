//! 领域 2（工作区/标签/面板）、领域 4（监控/进程）与领域 5（端口转发）。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use transom_ai::{
    HostMonitorAction, PortForwardKind, PortForwardOpsAction, ToolError, WorkspaceControlAction,
    parse_app_action,
};
use transom_core::{AiUiActionRequest, AiWorkspaceAction, ForwardId, SessionId, TabId};
use uuid::Uuid;

use super::AppBridgeTarget;
use super::forward_ops;
use super::{ControllerAppActionBridge, port_or, sync_ui_after_persist};
use crate::controller::Internal;

pub(super) async fn handle_workspace(
    bridge: &ControllerAppActionBridge,
    action: &str,
    args: &Value,
) -> Result<String, ToolError> {
    let action: WorkspaceControlAction = parse_app_action("workspace_control", action, args)?;
    bridge
        .request_ui_action(AiUiActionRequest::Workspace(action))
        .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveTabSnapshot {
    tab_id: TabId,
    session_id: Option<SessionId>,
    active: bool,
}

pub(super) async fn handle_forward(
    bridge: &ControllerAppActionBridge,
    action: &str,
    args: &Value,
) -> Result<String, ToolError> {
    let action: PortForwardOpsAction = parse_app_action("port_forward_ops", action, args)?;
    let explicit_session_id = optional_session_id(args, "port_forward_ops")?;
    let live_tabs = query_live_tabs(bridge).await;

    let request = match action {
        PortForwardOpsAction::List => {
            let session_id =
                resolve_list_session_id(&live_tabs, explicit_session_id, &bridge.deps.target)?;
            forward_ops::ForwardOpsRequest::List { session_id }
        }
        other => {
            build_live_forward_request(other, &live_tabs, explicit_session_id, &bridge.deps.target)?
        }
    };

    let (tx, rx) = oneshot::channel();
    bridge
        .deps
        .runtime
        .internal_tx
        .send_async(Internal::AiForwardOps {
            request,
            respond: tx,
        })
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: format!("控制平面动作通道已关闭: {error}"),
        })?;
    let response = tokio::time::timeout(Duration::from_secs(15), rx)
        .await
        .map_err(|_| ToolError::ExecutionTimeout { timeout_secs: 15 })?
        .map_err(|_| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: "控制平面未返回动作结果".to_owned(),
        })?
        .map_err(|reason| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason,
        })?;
    if let Some(catalog) = response.catalog {
        sync_ui_after_persist(
            bridge,
            "port_forward_ops",
            AiUiActionRequest::ReloadCatalog {
                catalog: Box::new(catalog),
            },
        )
        .await;
    }
    Ok(response.message)
}

fn parse_forward_id(raw: &str) -> Result<ForwardId, ToolError> {
    Uuid::parse_str(raw.trim())
        .map(ForwardId::from)
        .map_err(|error| ToolError::InvalidArguments {
            tool: "port_forward_ops",
            reason: format!("forward_id 非法: {error}"),
        })
}

fn optional_session_id(args: &Value, tool: &'static str) -> Result<Option<SessionId>, ToolError> {
    let Some(raw) = args.get("session_id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Uuid::parse_str(trimmed)
        .map(|id| Some(SessionId::from(id)))
        .map_err(|error| ToolError::InvalidArguments {
            tool,
            reason: format!("session_id 非法: {error}"),
        })
}

async fn query_live_tabs(bridge: &ControllerAppActionBridge) -> Vec<LiveTabSnapshot> {
    match bridge
        .request_ui_action(AiUiActionRequest::Workspace(AiWorkspaceAction::ListTabs))
        .await
    {
        Ok(raw) => parse_live_tabs(&raw),
        Err(error) => {
            log::debug!("实时查询活动标签页失败，回退至运行启动快照: {error}");
            Vec::new()
        }
    }
}

fn parse_live_tabs(raw: &str) -> Vec<LiveTabSnapshot> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut tabs = Vec::with_capacity(items.len());
    for item in items {
        let Some(tab_id) = item
            .get("tab_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s.trim()).ok())
            .map(TabId::from)
        else {
            continue;
        };
        let session_id = item
            .get("session_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s.trim()).ok())
            .map(SessionId::from);
        let active = item.get("active").and_then(Value::as_bool).unwrap_or(false);
        tabs.push(LiveTabSnapshot {
            tab_id,
            session_id,
            active,
        });
    }
    tabs
}

fn resolve_list_session_id(
    live_tabs: &[LiveTabSnapshot],
    explicit_session_id: Option<SessionId>,
    fallback: &AppBridgeTarget,
) -> Result<SessionId, ToolError> {
    if let Some(session_id) = explicit_session_id {
        return Ok(session_id);
    }
    if let Some(session_id) = live_tabs
        .iter()
        .find(|tab| tab.active)
        .and_then(|tab| tab.session_id)
    {
        return Ok(session_id);
    }
    fallback
        .active_session_id
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: "当前没有活动标签页或已指定会话".to_owned(),
        })
}

fn resolve_live_forward_target(
    live_tabs: &[LiveTabSnapshot],
    explicit_session_id: Option<SessionId>,
    fallback: &AppBridgeTarget,
) -> Result<(TabId, SessionId), ToolError> {
    if let Some(session_id) = explicit_session_id {
        let matched = live_tabs
            .iter()
            .find(|tab| tab.session_id == Some(session_id) && tab.active)
            .or_else(|| {
                live_tabs
                    .iter()
                    .find(|tab| tab.session_id == Some(session_id))
            });
        if let Some(tab) = matched {
            return Ok((tab.tab_id, session_id));
        }
        return Err(ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: format!("会话 {session_id} 当前未打开连接标签页"),
        });
    }
    if let Some(active) = live_tabs.iter().find(|tab| tab.active) {
        let session_id = active
            .session_id
            .ok_or_else(|| ToolError::ExecutionFailed {
                tool: "port_forward_ops",
                reason: "当前活动标签页未绑定已保存会话".to_owned(),
            })?;
        return Ok((active.tab_id, session_id));
    }
    let tab_id = fallback
        .active_tab_id
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: "当前没有活动标签页".to_owned(),
        })?;
    let session_id = fallback
        .active_session_id
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: "当前标签页未绑定已保存会话".to_owned(),
        })?;
    Ok((tab_id, session_id))
}

fn build_live_forward_request(
    action: PortForwardOpsAction,
    live_tabs: &[LiveTabSnapshot],
    explicit_session_id: Option<SessionId>,
    fallback: &AppBridgeTarget,
) -> Result<forward_ops::ForwardOpsRequest, ToolError> {
    let (tab_id, session_id) =
        resolve_live_forward_target(live_tabs, explicit_session_id, fallback)?;
    match action {
        PortForwardOpsAction::List => Ok(forward_ops::ForwardOpsRequest::List { session_id }),
        PortForwardOpsAction::Create {
            listen_host,
            listen_port,
            target_host,
            target_port,
            kind,
            name,
        } => Ok(forward_ops::ForwardOpsRequest::Create {
            tab_id,
            session_id,
            rule: forward_ops::build_rule(
                listen_host,
                listen_port,
                target_host,
                target_port,
                kind.unwrap_or(PortForwardKind::Local),
                name,
            )
            .map_err(|reason| ToolError::InvalidArguments {
                tool: "port_forward_ops",
                reason,
            })?,
        }),
        PortForwardOpsAction::Start { forward_id } => Ok(forward_ops::ForwardOpsRequest::Start {
            tab_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        }),
        PortForwardOpsAction::Stop { forward_id } => Ok(forward_ops::ForwardOpsRequest::Stop {
            tab_id,
            rule_id: parse_forward_id(&forward_id)?,
        }),
        PortForwardOpsAction::Delete { forward_id } => Ok(forward_ops::ForwardOpsRequest::Delete {
            tab_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        }),
        PortForwardOpsAction::Probe { forward_id } => Ok(forward_ops::ForwardOpsRequest::Probe {
            tab_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        }),
    }
}

pub(super) async fn handle_monitor(
    bridge: &ControllerAppActionBridge,
    action: &str,
    args: &Value,
) -> Result<String, ToolError> {
    let parsed: HostMonitorAction = parse_app_action("host_monitor", action, args)?;
    match parsed {
        HostMonitorAction::ToggleSampling { enabled } => {
            let enabled = enabled.unwrap_or(true);
            bridge
                .request_ui_action(AiUiActionRequest::SetHostSampling { enabled })
                .await
        }
        HostMonitorAction::Snapshot => monitor_snapshot(bridge).await,
        HostMonitorAction::ListProcesses => list_processes(bridge).await,
        HostMonitorAction::KillProcess { .. } => kill_process(bridge, args).await,
        HostMonitorAction::ProbeHost { .. } => probe_host(args).await,
    }
}

async fn monitor_snapshot(bridge: &ControllerAppActionBridge) -> Result<String, ToolError> {
    if let Some(remote) = &bridge.deps.target.active_remote {
        let out = remote
            .exec_command_capture(
                "uname -a; uptime; free -m; df -hT -x tmpfs -x devtmpfs; ss -tulnp 2>/dev/null | head -n 30",
            )
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "host_monitor",
                reason: e.to_string(),
            })?;
        return Ok(out.stdout);
    }

    let sampler = bridge.deps.runtime.local_processes.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = sampler.lock();
        let procs = guard.sample();
        let top: Vec<_> = procs
            .iter()
            .take(15)
            .map(|p| {
                json!({
                    "pid": p.pid,
                    "cmdline": p.cmdline,
                    "cpu_percent": p.cpu_percent,
                    "rss_bytes": p.rss_bytes,
                })
            })
            .collect();
        serde_json::to_string_pretty(&json!({
            "target": "local",
            "process_count": procs.len(),
            "top_processes": top,
        }))
        .unwrap_or_default()
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "host_monitor",
        reason: e.to_string(),
    })
}

async fn list_processes(bridge: &ControllerAppActionBridge) -> Result<String, ToolError> {
    if let Some(remote) = &bridge.deps.target.active_remote {
        let out = remote
            .exec_command_capture("ps -eo pid,ppid,user,%cpu,%mem,comm --sort=-%cpu | head -n 60")
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "host_monitor",
                reason: e.to_string(),
            })?;
        return Ok(out.stdout);
    }

    let sampler = bridge.deps.runtime.local_processes.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = sampler.lock();
        let mut procs = guard.sample();
        procs.sort_by(|a, b| {
            b.cpu_percent
                .partial_cmp(&a.cpu_percent)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let rows: Vec<_> = procs
            .into_iter()
            .take(60)
            .map(|p| {
                json!({
                    "pid": p.pid,
                    "user": p.user,
                    "cpu_percent": p.cpu_percent,
                    "rss_bytes": p.rss_bytes,
                    "cmdline": p.cmdline,
                    "args": p.args,
                })
            })
            .collect();
        serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".to_owned())
    })
    .await
    .map_err(|e| ToolError::ExecutionFailed {
        tool: "host_monitor",
        reason: e.to_string(),
    })
}

async fn kill_process(
    bridge: &ControllerAppActionBridge,
    args: &Value,
) -> Result<String, ToolError> {
    let pid = args["pid"]
        .as_u64()
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "host_monitor",
            reason: "kill_process 必须提供整数 pid".to_owned(),
        })?;
    let signal = match args["signal"].as_str().unwrap_or("TERM") {
        "KILL" | "9" => "9",
        _ => "15",
    };

    if let Some(remote) = &bridge.deps.target.active_remote {
        let out = remote
            .exec_command_capture(&format!("kill -{signal} {pid}"))
            .await
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "host_monitor",
                reason: e.to_string(),
            })?;
        if out.exit_status == Some(0) {
            return Ok(format!("已向远端进程 {pid} 发送信号 -{signal}"));
        }
        return Err(ToolError::ExecutionFailed {
            tool: "host_monitor",
            reason: out.stderr,
        });
    }

    let force = signal == "9";
    let sampler = bridge.deps.runtime.local_processes.clone();
    tokio::task::spawn_blocking(move || sampler.lock().kill(pid as u32, force))
        .await
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "host_monitor",
            reason: e.to_string(),
        })?
        .map_err(|e| ToolError::ExecutionFailed {
            tool: "host_monitor",
            reason: e,
        })?;
    Ok(format!("已终止本机进程 {pid}"))
}

async fn probe_host(args: &Value) -> Result<String, ToolError> {
    let host = args["host"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool: "host_monitor",
            reason: "probe_host 必须提供 host".to_owned(),
        })?
        .to_owned();
    let port = port_or(args, "port", "host_monitor", 22)?;
    let addr = format!("{host}:{port}");
    let started = std::time::Instant::now();
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    {
        Ok(Ok(_)) => Ok(format!(
            "TCP 拨测成功: {addr}（耗时 {} ms）",
            started.elapsed().as_millis()
        )),
        Ok(Err(e)) => Ok(format!("TCP 拨测失败: {addr}（{e}）")),
        Err(_) => Ok(format!("TCP 拨测超时（5s）: {addr}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use transom_ai::SessionScope;

    fn target(
        active_tab_id: Option<TabId>,
        active_session_id: Option<SessionId>,
    ) -> AppBridgeTarget {
        AppBridgeTarget {
            scope: SessionScope::Global,
            active_tab_id,
            active_connection_id: None,
            active_session_id,
            active_remote: None,
            active_sftp: None,
            conversation_id: None,
            allowed_capabilities: None,
            allowed_skills: None,
            current_turn_entry_id: Arc::new(parking_lot::RwLock::new(None)),
            headless_remotes: Default::default(),
        }
    }

    #[test]
    fn parse_live_tabs_reads_active_and_session_ids() {
        let tab_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let raw = serde_json::json!([
            {
                "tab_id": tab_id.to_string(),
                "title": "arm-free-2",
                "active": true,
                "session_id": session_id.to_string()
            }
        ])
        .to_string();
        let tabs = parse_live_tabs(&raw);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].tab_id, TabId::from(tab_id));
        assert_eq!(tabs[0].session_id, Some(SessionId::from(session_id)));
        assert!(tabs[0].active);
    }

    #[test]
    fn list_resolves_session_id_without_active_tab_snapshot() {
        let explicit = SessionId::from(Uuid::new_v4());
        let stale_fallback = target(None, None);
        assert_eq!(
            resolve_list_session_id(&[], Some(explicit), &stale_fallback).unwrap(),
            explicit
        );

        let live_tab = LiveTabSnapshot {
            tab_id: TabId::from(Uuid::new_v4()),
            session_id: Some(SessionId::from(Uuid::new_v4())),
            active: true,
        };
        assert_eq!(
            resolve_list_session_id(&[live_tab], None, &stale_fallback).unwrap(),
            live_tab.session_id.unwrap()
        );
    }

    #[test]
    fn live_target_prefers_matching_session_tab_over_stale_snapshot() {
        let s1 = SessionId::from(Uuid::new_v4());
        let t1 = TabId::from(Uuid::new_v4());
        let s2 = SessionId::from(Uuid::new_v4());
        let t2 = TabId::from(Uuid::new_v4());
        let tabs = [
            LiveTabSnapshot {
                tab_id: t1,
                session_id: Some(s1),
                active: false,
            },
            LiveTabSnapshot {
                tab_id: t2,
                session_id: Some(s2),
                active: true,
            },
        ];
        let fallback = target(None, None);
        assert_eq!(
            resolve_live_forward_target(&tabs, None, &fallback).unwrap(),
            (t2, s2)
        );
        assert_eq!(
            resolve_live_forward_target(&tabs, Some(s1), &fallback).unwrap(),
            (t1, s1)
        );
    }

    #[test]
    fn optional_session_id_rejects_invalid_uuid() {
        let args = serde_json::json!({ "session_id": "not-a-uuid" });
        assert!(matches!(
            optional_session_id(&args, "port_forward_ops"),
            Err(ToolError::InvalidArguments { .. })
        ));
    }
}
