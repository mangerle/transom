//! ACP 会话握手、初始化、会话恢复与模型选择。
//!
//! 设计原理（Why）：initialize、会话建立/恢复与模型切换属于一次性的连接协商，
//! 和后续长轮次事件流关注点不同。集中在此模块可把请求 ID、握手超时、能力协商
//! 与会话恢复封装为一个会话建立步骤，避免协议主循环持续膨胀。
//!
//! 会话恢复策略：优先使用 `session/load`，其次 `session/resume`；Agent 未声明
//! 任何恢复能力时回退为 `session/new` 并明确记录告警，不伪称已恢复上下文。

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};

use crate::acp_parse::{format_acp_rpc_error, wait_response, wait_response_raw, write_json_line};
use crate::protocol_lines::{MAX_PROTOCOL_LINE_BYTES, read_bounded_line};
use transom_ai_contracts::error::AiError;

use super::{AcpRunInput, AcpSessionInfo};

const ACP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// 单调递增的 JSON-RPC 请求 ID 分配器，确保同一会话内请求永不碰撞。
#[derive(Debug)]
pub(super) struct RpcIdSeq(i64);

impl RpcIdSeq {
    pub(super) fn new() -> Self {
        Self(0)
    }

    pub(super) fn next(&mut self) -> i64 {
        self.0 += 1;
        self.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AcpCapabilities {
    load_session: bool,
    resume_session: bool,
}

fn parse_capabilities(initialize_response: &Value) -> AcpCapabilities {
    let root = initialize_response
        .get("result")
        .unwrap_or(initialize_response);
    AcpCapabilities {
        load_session: root
            .pointer("/agentCapabilities/loadSession")
            .and_then(Value::as_bool)
            == Some(true),
        resume_session: root
            .pointer("/agentCapabilities/sessionCapabilities/resume")
            .is_some(),
    }
}

fn resolved_cwd(input: &AcpRunInput) -> String {
    if let Some(cwd) = input
        .resume
        .as_ref()
        .map(|resume| resume.cwd.trim())
        .filter(|cwd| !cwd.is_empty())
    {
        return cwd.to_owned();
    }
    if let Some(cwd) = input
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
    {
        return cwd.to_owned();
    }
    std::env::current_dir()
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| ".".to_owned())
}

fn mcp_servers_param(input: &AcpRunInput) -> Value {
    match &input.mcp_stdio_exe {
        Some(exe) if !exe.trim().is_empty() => json!([{
            "name": "transom",
            "command": exe,
            "args": ["--mcp-stdio"],
            "env": []
        }]),
        _ => json!([]),
    }
}

/// 完成 initialize、会话恢复/新建与可选模型切换，返回实际会话信息。
pub(super) async fn initialize_acp_session(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
) -> Result<AcpSessionInfo, AiError> {
    let server_name = &input.agent.name;
    let init_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "transom", "version": env!("CARGO_PKG_VERSION") }
            }
        }),
        server_name,
    )
    .await?;
    let init_response = wait_response(
        reader,
        init_id,
        ACP_HANDSHAKE_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    let capabilities = parse_capabilities(&init_response);
    let cwd = resolved_cwd(input);
    let mcp_servers = mcp_servers_param(input);

    let (session_id, resumed, session_cwd) = match input
        .resume
        .as_ref()
        .filter(|resume| !resume.external_session_id.trim().is_empty())
    {
        Some(resume) => {
            if let Some(method) = if capabilities.load_session {
                Some("session/load")
            } else if capabilities.resume_session {
                Some("session/resume")
            } else {
                None
            } {
                let restore_cwd = if resume.cwd.trim().is_empty() {
                    cwd.clone()
                } else {
                    resume.cwd.clone()
                };
                let request_id = id_seq.next();
                write_json_line(
                    stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "method": method,
                        "params": {
                            "sessionId": resume.external_session_id,
                            "cwd": restore_cwd,
                            "mcpServers": mcp_servers.clone()
                        }
                    }),
                    server_name,
                )
                .await?;
                let response = wait_restore_response(
                    input,
                    stdin,
                    reader,
                    request_id,
                    ACP_HANDSHAKE_TIMEOUT,
                    server_name,
                )
                .await?;
                if let Some(error) = response.get("error") {
                    return Err(AiError::AcpFailed {
                        agent: server_name.clone(),
                        reason: format!(
                            "恢复 ACP 会话失败（{method}）: {}",
                            format_acp_rpc_error(error, false)
                        ),
                    });
                }
                let restored_id = response
                    .pointer("/result/sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| resume.external_session_id.clone());
                (restored_id, true, restore_cwd)
            } else {
                log::warn!(
                    "ACP Agent（{server_name}）未声明 session/load 或 session/resume 能力，将为当前轮次新建外部会话"
                );
                let id = create_session(
                    input,
                    stdin,
                    reader,
                    id_seq,
                    server_name,
                    &cwd,
                    &mcp_servers,
                )
                .await?;
                (id, false, cwd)
            }
        }
        None => {
            let id = create_session(
                input,
                stdin,
                reader,
                id_seq,
                server_name,
                &cwd,
                &mcp_servers,
            )
            .await?;
            (id, false, cwd)
        }
    };

    if let Some(model_id) = input
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        set_session_model(input, stdin, reader, id_seq, &session_id, model_id).await?;
    }
    Ok(AcpSessionInfo {
        external_session_id: session_id,
        cwd: session_cwd,
        resumed,
    })
}

async fn create_session(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
    server_name: &str,
    cwd: &str,
    mcp_servers: &Value,
) -> Result<String, AiError> {
    let request_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/new",
            "params": {
                "cwd": cwd,
                "mcpServers": mcp_servers
            }
        }),
        server_name,
    )
    .await?;
    let response = wait_response(
        reader,
        request_id,
        ACP_HANDSHAKE_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    Ok(response
        .pointer("/result/sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("default")
        .to_owned())
}

/// 等待 `session/load` 或 `session/resume` 响应。
///
/// 恢复期间 Agent 可能回放历史并同时发起 `session/request_permission`；
/// 如果不立即答复，Agent 与恢复请求会互相等待直至超时，因此这里统一取消
/// 恢复期的权限请求，历史权限不进入本次交互。
async fn wait_restore_response(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    expected_id: i64,
    timeout: Duration,
    server_name: &str,
) -> Result<Value, AiError> {
    let deadline = Instant::now() + timeout;
    loop {
        if input.cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            return Err(AiError::Timeout {
                operation: format!("等待 ACP ({server_name}) 恢复会话响应"),
                timeout_secs: timeout.as_secs(),
            });
        }
        let line = tokio::select! {
            _ = input.cancel.cancelled() => return Err(AiError::Cancelled),
            res = tokio::time::timeout(
                remain,
                read_bounded_line(reader, MAX_PROTOCOL_LINE_BYTES),
            ) => {
                res.map_err(|_| AiError::Timeout {
                    operation: format!("等待 ACP ({server_name}) 恢复会话响应"),
                    timeout_secs: timeout.as_secs(),
                })?
            }
        }
        .map_err(|err| AiError::AcpFailed {
            agent: server_name.to_owned(),
            reason: err.to_string(),
        })?;
        let Some(line) = line else {
            return Err(AiError::AcpFailed {
                agent: server_name.to_owned(),
                reason: "ACP 子进程提前退出".to_owned(),
            });
        };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("id").and_then(Value::as_i64) == Some(expected_id) {
            return Ok(value);
        }
        if value.get("method").and_then(Value::as_str) == Some("session/request_permission")
            && let Some(request_id) = value.get("id").cloned()
        {
            log::debug!("ACP Agent（{server_name}）在会话恢复回放期间请求权限，已自动取消");
            let reply = json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": { "outcome": { "outcome": "cancelled" } }
            });
            write_json_line(stdin, &reply, server_name).await?;
        }
    }
}

async fn set_session_model(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
    session_id: &str,
    model_id: &str,
) -> Result<(), AiError> {
    let server_name = &input.agent.name;
    let set_model_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": set_model_id,
            "method": "session/set_model",
            "params": {
                "sessionId": session_id,
                "modelId": model_id
            }
        }),
        server_name,
    )
    .await?;
    let response = wait_response_raw(
        reader,
        set_model_id,
        ACP_HANDSHAKE_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    let Some(error) = response.get("error") else {
        return Ok(());
    };
    if error.get("code").and_then(Value::as_i64) == Some(-32601) {
        log::warn!(
            "ACP Agent（{server_name}）不支持 session/set_model，将沿用默认模型: {}",
            format_acp_rpc_error(error, false)
        );
        return Ok(());
    }
    Err(AiError::AcpFailed {
        agent: server_name.clone(),
        reason: format!(
            "切换 ACP 模型（{model_id}）失败: {}",
            format_acp_rpc_error(error, false)
        ),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{RpcIdSeq, initialize_acp_session, parse_capabilities};

    #[test]
    fn rpc_id_seq_is_strictly_monotonic_and_unique() {
        let mut sequence = RpcIdSeq::new();
        let ids: Vec<i64> = (0..10).map(|_| sequence.next()).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn parses_load_and_resume_capabilities() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": { "resume": {} }
                }
            }
        });
        let caps = parse_capabilities(&response);
        assert!(caps.load_session);
        assert!(caps.resume_session);

        let minimal = json!({ "result": { "agentCapabilities": {} } });
        let caps = parse_capabilities(&minimal);
        assert!(!caps.load_session);
        assert!(!caps.resume_session);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resumes_existing_session_with_load_and_cancels_replay_permissions() {
        use std::process::Stdio;
        use std::sync::Arc;
        use std::time::Duration;

        use parking_lot::RwLock;
        use tokio::io::BufReader;
        use tokio::process::Command;
        use tokio_util::sync::CancellationToken;
        use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
        use transom_ai_contracts::config::AcpAgentConfig;
        use transom_ai_contracts::policy::{ExecutionMode, HostProtection};

        use crate::acp::{AcpRunInput, AcpSessionResume};

        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"agentCapabilities":{"loadSession":true}}}\n' "$id"
      ;;
    *'"method":"session/load"'*)
      printf '{"jsonrpc":"2.0","method":"session/request_permission","id":77,"params":{}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"sessionId":"ext-restored"}}\n' "$id"
      ;;
  esac
done
"#;
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("启动假 ACP 服务失败");
        let mut stdin = child.stdin.take().expect("获取假服务 stdin 失败");
        let stdout = child.stdout.take().expect("获取假服务 stdout 失败");
        let mut reader = BufReader::new(stdout);
        let (events, _rx) = tokio::sync::mpsc::channel(1);
        let input = AcpRunInput {
            agent: AcpAgentConfig {
                id: "fake".to_owned(),
                name: "假 ACP".to_owned(),
                ..Default::default()
            },
            prompt: "hello".to_owned(),
            model: None,
            cwd: None,
            resume: Some(AcpSessionResume {
                external_session_id: "ext-old".to_owned(),
                cwd: "/tmp/project".to_owned(),
            }),
            session_capture: None,
            mcp_stdio_exe: None,
            events,
            execution_mode: Arc::new(RwLock::new(ExecutionMode::AllowAll)),
            protection: HostProtection::Normal,
            plan_mode: false,
            exec_policy_rules: Vec::new(),
            approval_scope: ApprovalScope::global("test"),
            approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::default())),
            cancel: CancellationToken::new(),
        };
        let mut id_seq = RpcIdSeq::new();
        let session = tokio::time::timeout(
            Duration::from_secs(5),
            initialize_acp_session(&input, &mut stdin, &mut reader, &mut id_seq),
        )
        .await
        .expect("恢复会话超时")
        .expect("恢复会话应成功");
        assert!(session.resumed);
        assert_eq!(session.external_session_id, "ext-restored");
        assert_eq!(session.cwd, "/tmp/project");
        child.kill().await.expect("清理假 ACP 服务失败");
    }
}
