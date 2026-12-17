//! 会话资源范围、审批授权缓存与统一资源诊断命令处理。

use std::path::Path;

use transom_ai::ApprovalScope;
use transom_core::{
    AiAppEvent, AiCommand, AiResourceDiagnostic, AiResourceKind, BUILTIN_TOOL_CATALOG,
};
use transom_store::AiStore;

use super::send_ai_event;
use crate::controller::state::{ControllerCtx, ControllerState};

/// 处理会话资源范围、授权缓存与资源诊断相关命令。
pub(in crate::controller) async fn handle_resource_command(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    cmd: AiCommand,
) {
    match cmd {
        AiCommand::LoadConversationResources {
            request_id,
            conversation_id,
        } => {
            let store = ctx.ai_store.clone();
            let cid = conversation_id.clone();
            let result = tokio::task::spawn_blocking(move || {
                store
                    .load_conversation_resource_scope(&cid)
                    .map_err(|err| err.to_string())
            })
            .await
            .map_err(|err| format!("加载会话资源范围任务异常结束: {err}"))
            .and_then(|res| res);
            match result {
                Ok(scope) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ConversationResourcesLoaded {
                            request_id,
                            conversation_id,
                            scope: Some(scope.unwrap_or_default()),
                            error: None,
                        },
                        "会话资源范围快照",
                    )
                    .await;
                }
                Err(error) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ConversationResourcesLoaded {
                            request_id,
                            conversation_id,
                            scope: None,
                            error: Some(error),
                        },
                        "会话资源范围加载失败",
                    )
                    .await;
                }
            }
        }
        AiCommand::SaveConversationResources {
            request_id: _,
            conversation_id,
            scope,
        } => {
            let normalized = scope.normalized();
            let store = ctx.ai_store.clone();
            let cid = conversation_id.clone();
            let saved = normalized.clone();
            let result = tokio::task::spawn_blocking(move || {
                store
                    .save_conversation_resource_scope(&cid, &saved)
                    .map_err(|err| err.to_string())
            })
            .await
            .map_err(|err| format!("保存会话资源范围任务异常结束: {err}"))
            .and_then(|res| res);
            let (scope, error) = match result {
                Ok(()) => (Some(normalized), None),
                Err(error) => (None, Some(error)),
            };
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::ConversationResourcesUpdated {
                    conversation_id,
                    scope,
                    error,
                },
                "会话资源范围保存结果",
            )
            .await;
        }
        AiCommand::LoadApprovalGrants {
            request_id,
            conversation_id,
        } => {
            let grants = state
                .ai
                .approval_grants
                .read()
                .list_grants_for_namespace(&conversation_id);
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::ApprovalGrantsLoaded {
                    request_id,
                    conversation_id,
                    grants,
                    error: None,
                },
                "审批授权缓存列表",
            )
            .await;
        }
        AiCommand::RevokeApprovalGrant {
            request_id,
            conversation_id,
            namespace,
            host_id,
            protection,
            prefix,
        } => {
            let scope = ApprovalScope::new(namespace, host_id, protection);
            let (removed, remaining) = {
                let mut grants = state.ai.approval_grants.write();
                let removed = grants.revoke_prefix(&scope, &prefix);
                let remaining = grants.list_grants_for_namespace(&conversation_id);
                (removed, remaining)
            };
            let error = if removed {
                None
            } else {
                Some("未找到要撤销的审批授权（可能已被撤销或会话已结束）".to_owned())
            };
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::ApprovalGrantsLoaded {
                    request_id,
                    conversation_id,
                    grants: remaining,
                    error,
                },
                "审批授权撤销结果",
            )
            .await;
        }
        AiCommand::ClearConversationApprovalGrants {
            request_id,
            conversation_id,
        } => {
            state
                .ai
                .approval_grants
                .write()
                .remove_namespace(&conversation_id);
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::ApprovalGrantsLoaded {
                    request_id,
                    conversation_id,
                    grants: Vec::new(),
                    error: None,
                },
                "清空会话审批授权缓存",
            )
            .await;
        }
        AiCommand::LoadResourceDiagnostics {
            request_id,
            conversation_id,
        } => {
            let settings = ctx.ai_config.snapshot();
            let store = ctx.ai_store.clone();
            let cid = conversation_id.clone();
            let result = tokio::task::spawn_blocking(move || {
                build_resource_diagnostics(&store, &settings, &cid)
            })
            .await
            .map_err(|err| format!("资源诊断任务异常结束: {err}"))
            .and_then(|res| res);
            match result {
                Ok(items) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ResourceDiagnosticsLoaded {
                            request_id,
                            conversation_id,
                            items,
                            error: None,
                        },
                        "资源诊断列表",
                    )
                    .await;
                }
                Err(error) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ResourceDiagnosticsLoaded {
                            request_id,
                            conversation_id,
                            items: Vec::new(),
                            error: Some(error),
                        },
                        "资源诊断加载失败",
                    )
                    .await;
                }
            }
        }
        AiCommand::ReadResourceDetail {
            request_id,
            conversation_id: _,
            kind,
            id,
        } => {
            let settings = ctx.ai_config.snapshot();
            let store = ctx.ai_store.clone();
            let result = tokio::task::spawn_blocking(move || {
                read_resource_detail(&store, &settings, kind, &id)
            })
            .await
            .map_err(|err| format!("读取资源详情任务异常结束: {err}"))
            .and_then(|res| res);
            match result {
                Ok(content) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ResourceDetailLoaded {
                            request_id,
                            content: Some(content),
                            error: None,
                        },
                        "资源详情读取结果",
                    )
                    .await;
                }
                Err(error) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ResourceDetailLoaded {
                            request_id,
                            content: None,
                            error: Some(error),
                        },
                        "资源详情读取失败",
                    )
                    .await;
                }
            }
        }
        _ => {}
    }
}

fn build_resource_diagnostics(
    store: &AiStore,
    settings: &transom_ai::AiSettings,
    conversation_id: &str,
) -> Result<Vec<AiResourceDiagnostic>, String> {
    let scope = store
        .load_conversation_resource_scope(conversation_id)
        .map_err(|err| err.to_string())?
        .unwrap_or_default()
        .normalized();
    let mut items = Vec::new();
    for skill in store.load_skills_cached(&settings.disabled_skills) {
        let allowed = scope.allows_skill(&skill.id, &skill.command);
        let resource_note = if skill.resources.is_empty() {
            String::new()
        } else {
            format!(" · 附带资源 {} 个", skill.resources.len())
        };
        items.push(AiResourceDiagnostic {
            kind: AiResourceKind::Skill,
            id: skill.id,
            name: skill.title,
            enabled: skill.enabled,
            available: true,
            allowed_in_session: allowed && skill.enabled,
            detail: format!("{} · {}{resource_note}", skill.command, skill.description),
            install_command: None,
        });
    }
    for entry in BUILTIN_TOOL_CATALOG {
        let allowed = scope.allows_tool(entry.name) && scope.allows_capability(entry.capability);
        items.push(AiResourceDiagnostic {
            kind: AiResourceKind::Tool,
            id: entry.name.to_owned(),
            name: entry.name.to_owned(),
            enabled: true,
            available: true,
            allowed_in_session: allowed,
            detail: format!("扩展能力：{}", entry.capability.as_str()),
            install_command: None,
        });
    }
    items.push(AiResourceDiagnostic {
        kind: AiResourceKind::McpServer,
        id: "transom".to_owned(),
        name: "Transom Built-in MCP".to_owned(),
        enabled: true,
        available: true,
        allowed_in_session: scope.allows_mcp("transom"),
        detail: "内置反向 MCP 服务（stdio / 本地 Socket）".to_owned(),
        install_command: None,
    });
    for server in &settings.mcp_servers {
        let valid = server.normalized();
        let allowed = scope.allows_mcp(&server.id);
        items.push(AiResourceDiagnostic {
            kind: AiResourceKind::McpServer,
            id: server.id.clone(),
            name: server.name.clone(),
            enabled: server.enabled,
            available: valid.is_ok(),
            allowed_in_session: allowed && server.enabled,
            detail: valid
                .map(|cfg| {
                    let args = if cfg.args.is_empty() {
                        String::new()
                    } else {
                        format!(" {}", cfg.args.join(" "))
                    };
                    format!("{}{args}", cfg.command)
                })
                .unwrap_or_else(|err| err),
            install_command: None,
        });
    }
    for agent in &settings.acp_agents {
        let available = command_available(&agent.command);
        let install = agent.install_command.trim();
        items.push(AiResourceDiagnostic {
            kind: AiResourceKind::AcpAgent,
            id: agent.id.clone(),
            name: agent.name.clone(),
            enabled: agent.enabled,
            available,
            allowed_in_session: agent.enabled,
            detail: if available {
                format!("命令可用：{}", agent.command)
            } else {
                format!("未在 PATH 中找到可执行文件：{}", agent.command)
            },
            install_command: (!install.is_empty()).then(|| install.to_owned()),
        });
    }
    Ok(items)
}

fn read_resource_detail(
    store: &AiStore,
    settings: &transom_ai::AiSettings,
    kind: AiResourceKind,
    id: &str,
) -> Result<String, String> {
    match kind {
        AiResourceKind::Skill => {
            let skills = store.load_skills_cached(&settings.disabled_skills);
            let skill = skills
                .into_iter()
                .find(|skill| {
                    skill.id.eq_ignore_ascii_case(id) || skill.command.eq_ignore_ascii_case(id)
                })
                .ok_or_else(|| format!("未找到技能 `{id}`"))?;
            let resources = if skill.resources.is_empty() {
                "无".to_owned()
            } else {
                skill.resources.join("、")
            };
            Ok(format!(
                "# {} ({})\n状态：{}\n描述：{}\n附带资源：{}\n\n{}",
                skill.title,
                skill.command,
                if skill.enabled {
                    "已启用"
                } else {
                    "已禁用"
                },
                skill.description,
                resources,
                skill.prompt_template
            ))
        }
        AiResourceKind::Tool => {
            let entry = BUILTIN_TOOL_CATALOG
                .iter()
                .find(|entry| entry.name == id)
                .ok_or_else(|| format!("未找到内置工具 `{id}`"))?;
            Ok(format!(
                "工具：{}\n扩展能力：{}",
                entry.name,
                entry.capability.as_str()
            ))
        }
        AiResourceKind::McpServer => {
            if id == "transom" {
                return Ok(
                    "Transom Built-in MCP Server\n命令: 当前可执行文件 --mcp-stdio\n用途: 向 ACP 外部 Agent 暴露 Transom 受控运维工具"
                        .to_owned(),
                );
            }
            let server = settings
                .mcp_servers
                .iter()
                .find(|server| server.id == id)
                .ok_or_else(|| format!("未找到 MCP Server `{id}`"))?;
            serde_json::to_string_pretty(server).map_err(|err| err.to_string())
        }
        AiResourceKind::AcpAgent => {
            let agent = settings
                .acp_agents
                .iter()
                .find(|agent| agent.id == id)
                .ok_or_else(|| format!("未找到 ACP Agent `{id}`"))?;
            serde_json::to_string_pretty(&serde_json::json!({
                "id": agent.id,
                "name": agent.name,
                "command": agent.command,
                "args": agent.args,
                "enabled": agent.enabled,
                "default_model": agent.default_model,
                "context_window": agent.context_window,
                "install_command": agent.install_command,
                "capabilities": agent.capabilities,
                "config_options": agent.config_options,
            }))
            .map_err(|err| err.to_string())
        }
    }
}

fn command_available(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    if command.contains(std::path::MAIN_SEPARATOR) || command.contains('/') {
        return executable_file(Path::new(command));
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| executable_file(&dir.join(command)))
}

fn executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{build_resource_diagnostics, read_resource_detail};
    use transom_ai::AiSettings;
    use transom_core::{
        AiConversationResourceScope, AiMcpServerConfig, AiPanelCapability, AiResourceKind,
    };
    use transom_store::AiStore;

    #[test]
    fn diagnostics_and_detail_respect_scope_and_global_config() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let settings = AiSettings {
            mcp_servers: vec![AiMcpServerConfig {
                id: "mcp-fs".to_owned(),
                name: "Filesystem".to_owned(),
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "server-fs".to_owned()],
                enabled: true,
            }],
            ..Default::default()
        };
        let scope = AiConversationResourceScope {
            allowed_skills: Some(Vec::new()),
            allowed_tools: Some(vec!["update_plan".to_owned()]),
            allowed_mcp_servers: Some(Vec::new()),
            allowed_capabilities: Some(vec![AiPanelCapability::CoreTools]),
        };
        store
            .save_conversation_resource_scope("conv-1", &scope)
            .expect("应保存会话范围");
        let items = build_resource_diagnostics(&store, &settings, "conv-1").expect("诊断应成功");
        let tool_update = items
            .iter()
            .find(|item| item.kind == AiResourceKind::Tool && item.id == "update_plan")
            .expect("应包含 update_plan");
        assert!(tool_update.allowed_in_session);
        let remote = items
            .iter()
            .find(|item| item.kind == AiResourceKind::Tool && item.id == "remote_exec")
            .expect("应包含 remote_exec");
        assert!(!remote.allowed_in_session);
        let mcp = items
            .iter()
            .find(|item| item.kind == AiResourceKind::McpServer && item.id == "mcp-fs")
            .expect("应包含 MCP Server");
        assert!(!mcp.allowed_in_session);
        assert!(items.iter().any(|item| item.kind == AiResourceKind::Skill));
        let detail = read_resource_detail(&store, &settings, AiResourceKind::McpServer, "mcp-fs")
            .expect("应读取 MCP 详情");
        assert!(detail.contains("server-fs"));
        assert!(
            read_resource_detail(&store, &settings, AiResourceKind::McpServer, "missing").is_err()
        );
    }
}
