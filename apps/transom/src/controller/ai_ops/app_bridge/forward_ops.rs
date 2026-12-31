//! AI 端口转发动作的控制平面执行器。
//!
//! 设计原理（Why）：
//! - 转发规则的创建、删除与持久化属于领域状态，不应由 GPUI 事件回调直接写盘；
//! - 控制平面主循环串行处理目录变更，成功后仅通知 UI 刷新快照，避免界面状态与磁盘漂移。

use serde_json::json;
use transom_core::{
    ConnectionId, ForwardCommand, ForwardId, ForwardKind, ForwardRule, SessionCatalog, SessionId,
    TabId,
};

use crate::controller::commands::forward::handle_forward_command;
use crate::controller::state::{ControllerCtx, ControllerState};

/// 控制平面执行的一次端口转发动作。
pub(in crate::controller) enum ForwardOpsRequest {
    List {
        session_id: SessionId,
    },
    Create {
        tab_id: TabId,
        session_id: SessionId,
        rule: ForwardRule,
    },
    Start {
        tab_id: TabId,
        session_id: SessionId,
        rule_id: ForwardId,
    },
    Stop {
        tab_id: TabId,
        rule_id: ForwardId,
    },
    Delete {
        tab_id: TabId,
        session_id: SessionId,
        rule_id: ForwardId,
    },
    Probe {
        tab_id: TabId,
        session_id: SessionId,
        rule_id: ForwardId,
    },
}

fn resolve_connection_id(state: &ControllerState, tab_id: TabId) -> Result<ConnectionId, String> {
    state
        .sessions
        .get(&tab_id)
        .map(|session| session.connection_id)
        .ok_or_else(|| "当前标签页未建立连接".to_owned())
}

/// 控制平面动作结果；目录变更时携带最新快照供 UI 无重读刷新。
pub(in crate::controller) struct ForwardOpsResponse {
    pub(in crate::controller) message: String,
    pub(in crate::controller) catalog: Option<SessionCatalog>,
}

/// 执行端口转发动作并返回面向模型的摘要。
///
/// # Errors
/// 当前会话缺失、规则不存在、目录读写失败或参数非法时返回中文错误。
pub(in crate::controller) async fn execute(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    request: ForwardOpsRequest,
) -> Result<ForwardOpsResponse, String> {
    match request {
        ForwardOpsRequest::List { session_id, .. } => list_forwards(ctx, session_id).await,
        ForwardOpsRequest::Create {
            tab_id,
            session_id,
            rule,
        } => {
            let connection_id = resolve_connection_id(state, tab_id)?;
            let rule_id = rule.id;
            let catalog = mutate_catalog(ctx, move |catalog| {
                let session = catalog
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == session_id)
                    .ok_or_else(|| format!("未找到已保存会话 {session_id}"))?;
                session.forwards.push(rule.clone());
                session.touch();
                Ok(())
            })
            .await?;
            let rule = catalog
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .and_then(|session| session.forwards.iter().find(|rule| rule.id == rule_id))
                .cloned()
                .ok_or_else(|| format!("创建后未找到端口转发规则 {rule_id}"))?;
            handle_forward_command(
                state,
                ctx,
                ForwardCommand::ForwardStart {
                    tab_id,
                    connection_id,
                    rule,
                },
            )
            .await;
            Ok(ForwardOpsResponse {
                message: format!("已创建并启动端口转发 forward_id: {rule_id}"),
                catalog: Some(catalog),
            })
        }
        ForwardOpsRequest::Start {
            tab_id,
            session_id,
            rule_id,
        } => {
            let connection_id = resolve_connection_id(state, tab_id)?;
            let rule = load_rule(ctx, session_id, rule_id).await?;
            handle_forward_command(
                state,
                ctx,
                ForwardCommand::ForwardStart {
                    tab_id,
                    connection_id,
                    rule,
                },
            )
            .await;
            Ok(ForwardOpsResponse {
                message: format!("已请求启动端口转发 {rule_id}"),
                catalog: None,
            })
        }
        ForwardOpsRequest::Stop { tab_id, rule_id } => {
            let connection_id = resolve_connection_id(state, tab_id)?;
            handle_forward_command(
                state,
                ctx,
                ForwardCommand::ForwardStop {
                    tab_id,
                    connection_id,
                    rule_id,
                },
            )
            .await;
            Ok(ForwardOpsResponse {
                message: format!("已请求停止端口转发 {rule_id}"),
                catalog: None,
            })
        }
        ForwardOpsRequest::Delete {
            tab_id,
            session_id,
            rule_id,
        } => {
            let connection_id = state
                .sessions
                .get(&tab_id)
                .map(|session| session.connection_id);
            let catalog = mutate_catalog(ctx, move |catalog| {
                let session = catalog
                    .sessions
                    .iter_mut()
                    .find(|session| session.id == session_id)
                    .ok_or_else(|| format!("未找到已保存会话 {session_id}"))?;
                let before = session.forwards.len();
                session.forwards.retain(|rule| rule.id != rule_id);
                if session.forwards.len() == before {
                    return Err(format!("未找到端口转发规则 {rule_id}"));
                }
                session.touch();
                Ok(())
            })
            .await?;
            if let Some(connection_id) = connection_id {
                handle_forward_command(
                    state,
                    ctx,
                    ForwardCommand::ForwardStop {
                        tab_id,
                        connection_id,
                        rule_id,
                    },
                )
                .await;
            }
            Ok(ForwardOpsResponse {
                message: format!("已删除端口转发规则 {rule_id}"),
                catalog: Some(catalog),
            })
        }
        ForwardOpsRequest::Probe {
            tab_id,
            session_id,
            rule_id,
        } => {
            let connection_id = resolve_connection_id(state, tab_id)?;
            let rule = load_rule(ctx, session_id, rule_id).await?;
            handle_forward_command(
                state,
                ctx,
                ForwardCommand::ForwardProbe {
                    tab_id,
                    connection_id,
                    rule_id,
                    rule,
                },
            )
            .await;
            Ok(ForwardOpsResponse {
                message: format!("已发起端口转发探测 {rule_id}"),
                catalog: None,
            })
        }
    }
}

async fn list_forwards(
    ctx: &ControllerCtx,
    session_id: SessionId,
) -> Result<ForwardOpsResponse, String> {
    let store = ctx.session_store.clone();
    let catalog = tokio::task::spawn_blocking(move || store.load())
        .await
        .map_err(|error| format!("读取会话目录任务异常: {error}"))?
        .map_err(|error| error.to_string())?;
    let rules = catalog
        .sessions
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.forwards.clone())
        .ok_or_else(|| format!("未找到已保存会话 {session_id}"))?;
    let message = serde_json::to_string_pretty(&json!(rules))
        .map_err(|error| format!("序列化端口转发规则失败: {error}"))?;
    Ok(ForwardOpsResponse {
        message,
        catalog: None,
    })
}

async fn load_rule(
    ctx: &ControllerCtx,
    session_id: SessionId,
    rule_id: ForwardId,
) -> Result<ForwardRule, String> {
    let store = ctx.session_store.clone();
    tokio::task::spawn_blocking(move || {
        let catalog = store.load()?;
        catalog
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.forwards.iter().find(|rule| rule.id == rule_id))
            .cloned()
            .ok_or_else(|| {
                transom_core::AppError::with_detail(
                    transom_core::ErrorCode::ForwardFailed,
                    format!("未找到端口转发规则 {rule_id}"),
                )
            })
    })
    .await
    .map_err(|error| format!("读取端口转发规则任务异常: {error}"))?
    .map_err(|error| error.to_string())
}

async fn mutate_catalog(
    ctx: &ControllerCtx,
    mutator: impl FnOnce(&mut SessionCatalog) -> Result<(), String> + Send + 'static,
) -> Result<SessionCatalog, String> {
    let store = ctx.session_store.clone();
    tokio::task::spawn_blocking(move || {
        let mut catalog = store.load().map_err(|error| error.to_string())?;
        mutator(&mut catalog)?;
        store.save(&catalog).map_err(|error| error.to_string())?;
        Ok(catalog)
    })
    .await
    .map_err(|error| format!("更新会话目录任务异常: {error}"))?
}

/// 根据强类型动作构造端口转发规则。
///
/// # Errors
/// 监听端口缺失、非动态转发缺少目标端口或名称非法时返回错误。
pub(in crate::controller) fn build_rule(
    listen_host: Option<String>,
    listen_port: Option<u16>,
    target_host: Option<String>,
    target_port: Option<u16>,
    kind: transom_ai::PortForwardKind,
    name: Option<String>,
) -> Result<ForwardRule, String> {
    let listen_host = listen_host
        .filter(|host| !host.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let listen_port = listen_port.ok_or_else(|| "create 必须提供 listen_port".to_owned())?;
    let bind = transom_core::BindAddress {
        host: listen_host,
        port: listen_port,
    };
    let kind = match kind {
        transom_ai::PortForwardKind::Dynamic => ForwardKind::Dynamic {
            bind,
            socks: transom_core::SocksOptions::default(),
        },
        transom_ai::PortForwardKind::Remote => ForwardKind::Remote {
            bind,
            target: target_address(target_host, target_port)?,
        },
        transom_ai::PortForwardKind::Local => ForwardKind::Local {
            bind,
            target: target_address(target_host, target_port)?,
        },
    };
    let name = name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "AI Forward".to_owned());
    Ok(ForwardRule::new(name, kind))
}

fn target_address(
    host: Option<String>,
    port: Option<u16>,
) -> Result<transom_core::TargetAddress, String> {
    let host = host
        .filter(|host| !host.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let port = port.ok_or_else(|| "非动态端口转发必须提供 target_port".to_owned())?;
    Ok(transom_core::TargetAddress { host, port })
}

#[cfg(test)]
mod tests {
    use transom_ai::PortForwardKind;
    use transom_core::ForwardKind;

    use super::build_rule;

    #[test]
    fn local_forward_requires_target_port_while_dynamic_does_not() {
        assert!(
            build_rule(
                Some("127.0.0.1".to_owned()),
                Some(8080),
                Some("127.0.0.1".to_owned()),
                None,
                PortForwardKind::Local,
                None,
            )
            .is_err()
        );
        let rule = build_rule(
            Some("127.0.0.1".to_owned()),
            Some(1080),
            None,
            None,
            PortForwardKind::Dynamic,
            Some("本地代理".to_owned()),
        )
        .expect("动态转发无需目标端口");
        assert!(matches!(rule.kind, ForwardKind::Dynamic { .. }));
    }
}
