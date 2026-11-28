//! ACP 会话握手、初始化与模型选择。
//!
//! 设计原理（Why）：initialize 与 session/new 属于一次性的连接协商，和后续
//! 长轮次事件流关注点不同。集中在此模块可把请求 ID、握手超时与可选模型切换
//! 封装为一个会话建立步骤，避免协议主循环持续膨胀。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};

use crate::acp_parse::{format_acp_rpc_error, wait_response, wait_response_raw, write_json_line};
use transom_ai_contracts::error::AiError;

use super::AcpRunInput;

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

/// 完成 initialize、session/new 与可选模型切换，返回会话 ID。
pub(super) async fn initialize_acp_session(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
) -> Result<String, AiError> {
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
    wait_response(
        reader,
        init_id,
        ACP_HANDSHAKE_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;

    let mcp_servers = match &input.mcp_stdio_exe {
        Some(exe) if !exe.trim().is_empty() => json!([{
            "name": "transom",
            "command": exe,
            "args": ["--mcp-stdio"],
            "env": []
        }]),
        _ => json!([]),
    };
    let new_session_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": new_session_id,
            "method": "session/new",
            "params": {
                "cwd": input.cwd.clone().unwrap_or_else(|| ".".to_owned()),
                "mcpServers": mcp_servers
            }
        }),
        server_name,
    )
    .await?;
    let new_resp = wait_response(
        reader,
        new_session_id,
        ACP_HANDSHAKE_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    let session_id = new_resp
        .pointer("/result/sessionId")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_owned();

    if let Some(model_id) = input
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        set_session_model(input, stdin, reader, id_seq, &session_id, model_id).await?;
    }
    Ok(session_id)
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
    use super::RpcIdSeq;

    #[test]
    fn rpc_id_seq_is_strictly_monotonic_and_unique() {
        let mut sequence = RpcIdSeq::new();
        let ids: Vec<i64> = (0..10).map(|_| sequence.next()).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    }
}
