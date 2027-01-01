//! 领域 6：容器工作区。

use std::time::Duration;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use transom_ai::ToolError;
use transom_container::{Engine, discover_all};
use transom_core::{AiUiActionRequest, ContainerLifecycleAction};

use super::ControllerAppActionBridge;
use super::container_deploy;
use crate::controller::ai_ops::process::{MAX_PROCESS_CAPTURE_BYTES, capture_command_output};

pub(super) async fn handle_container(
    bridge: &ControllerAppActionBridge,
    action: &str,
    args: &Value,
) -> Result<String, ToolError> {
    if action == "open_exec_terminal" {
        return bridge
            .request_ui_action(AiUiActionRequest::OpenContainerExecTerminal)
            .await;
    }
    if action == "create_and_start_container" {
        return container_deploy::create_and_start_container(bridge, args).await;
    }
    if action == "deploy_compose_yaml" {
        return container_deploy::deploy_compose_yaml(bridge, args).await;
    }
    if action == "discover_engines" {
        let (engines, failures) = discover_all().await;
        let list: Vec<Value> = engines
            .iter()
            .map(|e| {
                json!({
                    "kind": e.info.engine.kind.label(),
                    "endpoint": e.info.engine.endpoint.describe(),
                    "version": e.info.version,
                    "platform": e.info.platform,
                    "cli_backend": e.info.cli_backend,
                })
            })
            .collect();
        return serde_json::to_string_pretty(&json!({ "engines": list, "failures": failures }))
            .map_err(|e| ToolError::ExecutionFailed {
                tool: "container_workspace",
                reason: e.to_string(),
            });
    }
    if matches!(action, "compose_up" | "compose_down") {
        return container_deploy::handle_compose_lifecycle(bridge, action, args).await;
    }

    let engine = container_deploy::pick_local_engine(args["engine_id"].as_str()).await?;
    dispatch_engine_action(&engine, action, args, bridge.deps.runtime.cancel.clone()).await
}

async fn dispatch_engine_action(
    engine: &Engine,
    action: &str,
    args: &Value,
    cancel: CancellationToken,
) -> Result<String, ToolError> {
    match action {
        "list_containers" => {
            let mut list = engine.list_containers().await.map_err(map_container_err)?;
            if !args["all"].as_bool().unwrap_or(true) {
                list.retain(|c| format!("{:?}", c.state) == "Running");
            }
            to_json_str(&list)
        }
        "inspect_container" => {
            let cid = req_arg(args, "container_id", "container_workspace")?;
            let detail = engine
                .inspect_container(cid)
                .await
                .map_err(map_container_err)?;
            to_json_str(&detail)
        }
        "container_logs" => {
            let cid = req_arg(args, "container_id", "container_workspace")?;
            let tail = args["tail"].as_u64().unwrap_or(200).clamp(10, 2000) as usize;
            let cli_bin = match engine.info.engine.kind {
                transom_core::ContainerEngineKind::Podman => "podman",
                _ => "docker",
            };
            let mut command = tokio::process::Command::new(cli_bin);
            command.args(["logs", "--tail", &tail.to_string(), cid]);
            let output = capture_command_output(
                &mut command,
                "container_workspace",
                Duration::from_secs(30),
                cancel,
                MAX_PROCESS_CAPTURE_BYTES,
            )
            .await?;
            let mut text = format!("{}{}", output.stdout_lossy(), output.stderr_lossy());
            if output.stdout_truncated || output.stderr_truncated {
                text.push_str("\n[容器日志超过上限，已截断]");
            }
            Ok(text)
        }
        "start_container" | "stop_container" | "restart_container" | "remove_container" => {
            let cid = req_arg(args, "container_id", "container_workspace")?;
            let act = match action {
                "start_container" => ContainerLifecycleAction::Start,
                "stop_container" => ContainerLifecycleAction::Stop,
                "restart_container" => ContainerLifecycleAction::Restart,
                _ => ContainerLifecycleAction::Remove {
                    force: args["force"].as_bool().unwrap_or(false),
                },
            };
            engine
                .lifecycle(cid, act)
                .await
                .map_err(map_container_err)?;
            Ok(format!("容器操作完成: {action} -> {cid}"))
        }
        "list_images" => to_json_str(&engine.list_images().await.map_err(map_container_err)?),
        "pull_image" => {
            let img = req_arg(args, "image", "container_workspace")?;
            engine
                .pull_image(img, &mut |_, _| {})
                .await
                .map_err(map_container_err)?;
            Ok(format!("已拉取镜像: {img}"))
        }
        "remove_image" => {
            let img = req_arg(args, "image", "container_workspace")?;
            let force = args["force"].as_bool().unwrap_or(false);
            engine
                .remove_image(img, force)
                .await
                .map_err(map_container_err)?;
            Ok(format!("已移除镜像: {img}"))
        }
        "list_networks" => to_json_str(&engine.list_networks().await.map_err(map_container_err)?),
        "list_volumes" => to_json_str(&engine.list_volumes().await.map_err(map_container_err)?),
        other => Err(ToolError::InvalidArguments {
            tool: "container_workspace",
            reason: format!("未知容器操作: {other}"),
        }),
    }
}

fn req_arg<'a>(args: &'a Value, key: &str, tool: &'static str) -> Result<&'a str, ToolError> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidArguments {
            tool,
            reason: format!("缺少必要参数 {key}"),
        })
}

fn to_json_str<T: serde::Serialize>(val: &T) -> Result<String, ToolError> {
    serde_json::to_string_pretty(val).map_err(|e| ToolError::ExecutionFailed {
        tool: "app_bridge",
        reason: e.to_string(),
    })
}

fn map_container_err(err: transom_container::ContainerError) -> ToolError {
    ToolError::ExecutionFailed {
        tool: "container_workspace",
        reason: err.to_string(),
    }
}
