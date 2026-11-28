//! 领域 2（工作区/标签/面板）、领域 4（监控/进程）与领域 5（端口转发）。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use transom_ai::{
    HostMonitorAction, PortForwardKind, PortForwardOpsAction, ToolError, WorkspaceControlAction,
    parse_app_action,
};
use transom_core::{AiUiActionRequest, ForwardId};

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

pub(super) async fn handle_forward(
    bridge: &ControllerAppActionBridge,
    action: &str,
    args: &Value,
) -> Result<String, ToolError> {
    let action: PortForwardOpsAction = parse_app_action("port_forward_ops", action, args)?;
    let tab_id = bridge
        .deps
        .target
        .active_tab_id
        .ok_or_else(|| ToolError::ExecutionFailed {
            tool: "port_forward_ops",
            reason: "当前没有活动标签页".to_owned(),
        })?;
    let connection_id =
        bridge
            .deps
            .target
            .active_connection_id
            .ok_or_else(|| ToolError::ExecutionFailed {
                tool: "port_forward_ops",
                reason: "当前标签页未建立连接".to_owned(),
            })?;
    let session_id =
        bridge
            .deps
            .target
            .active_session_id
            .ok_or_else(|| ToolError::ExecutionFailed {
                tool: "port_forward_ops",
                reason: "当前标签页未绑定已保存会话".to_owned(),
            })?;
    let request = match action {
        PortForwardOpsAction::List => forward_ops::ForwardOpsRequest::List { session_id },
        PortForwardOpsAction::Create {
            listen_host,
            listen_port,
            target_host,
            target_port,
            kind,
            name,
        } => forward_ops::ForwardOpsRequest::Create {
            tab_id,
            connection_id,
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
        },
        PortForwardOpsAction::Start { forward_id } => forward_ops::ForwardOpsRequest::Start {
            tab_id,
            connection_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        },
        PortForwardOpsAction::Stop { forward_id } => forward_ops::ForwardOpsRequest::Stop {
            tab_id,
            connection_id,
            rule_id: parse_forward_id(&forward_id)?,
        },
        PortForwardOpsAction::Delete { forward_id } => forward_ops::ForwardOpsRequest::Delete {
            tab_id,
            connection_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        },
        PortForwardOpsAction::Probe { forward_id } => forward_ops::ForwardOpsRequest::Probe {
            tab_id,
            connection_id,
            session_id,
            rule_id: parse_forward_id(&forward_id)?,
        },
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
    uuid::Uuid::parse_str(raw.trim())
        .map(ForwardId::from)
        .map_err(|error| ToolError::InvalidArguments {
            tool: "port_forward_ops",
            reason: format!("forward_id 非法: {error}"),
        })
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
