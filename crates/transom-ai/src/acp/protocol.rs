//! ACP 单轮 prompt 事件循环、限流重试与权限请求分派。
//!
//! 设计原理（Why）：握手完成后，协议主体只处理一条 prompt 请求的有序事件流。
//! 将重试状态机独立成模块，可明确区分“会话建立失败”和“轮次执行失败”，并让
//! 每次读取都受统一超时与取消令牌约束。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};

use crate::acp_handlers::{
    AcpTurnState, finalize_acp_turn, handle_acp_permission, handle_acp_update,
};
use crate::acp_parse::{
    format_acp_rpc_error, is_retryable_acp_error, parse_acp_update, write_json_line,
};
use crate::protocol_lines::{MAX_PROTOCOL_LINE_BYTES, read_bounded_line};
use crate::runner::AgentEvent;
use crate::stage::try_emit_stage;
use transom_ai_contracts::error::AiError;
use transom_core::AiRunStage;

use super::AcpRunInput;
use super::capabilities::build_prompt_blocks;
use super::session::{RpcIdSeq, initialize_acp_session};

const ACP_TURN_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_RETRIES: usize = 2;

/// 驱动一次完整 ACP 对话：初始化会话、发送 prompt、消费更新并完成轮次。
pub(super) async fn drive_acp_protocol(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
) -> Result<(), AiError> {
    let server_name = &input.agent.name;
    let mut id_seq = RpcIdSeq::new();
    if input
        .resume
        .as_ref()
        .is_some_and(|resume| !resume.external_session_id.trim().is_empty())
    {
        try_emit_stage(&input.events, AiRunStage::RestoringAcpSession);
    }
    let session = initialize_acp_session(input, stdin, reader, &mut id_seq).await?;
    let session_id = session.external_session_id.clone();
    let prompt_blocks = build_prompt_blocks(
        &input.prompt,
        &input.images_base64,
        session.capabilities.image_input,
        &input.agent.name,
    )?;
    if let Some(capture) = &input.session_capture {
        *capture.lock() = Some(session.clone());
    }
    input
        .events
        .send(AgentEvent::AcpSessionEstablished(session))
        .await
        .map_err(|_| AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "ACP 事件接收端已关闭，运行已终止".to_owned(),
        })?;
    try_emit_stage(&input.events, AiRunStage::WaitingModel);

    let mut prompt_req_id = id_seq.next();
    let mut attempt = 0usize;
    let mut state = AcpTurnState::new();

    'retry: loop {
        write_prompt(input, stdin, &session_id, prompt_req_id, &prompt_blocks).await?;
        loop {
            if input.cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            let Some(line) = read_next_line(input, reader, server_name).await? else {
                break 'retry;
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };

            if message.get("id").and_then(Value::as_i64) == Some(prompt_req_id) {
                match prompt_response_error(&message, &state, attempt) {
                    Some(retry) if retry => {
                        attempt += 1;
                        prompt_req_id = id_seq.next();
                        state.reset_for_retry();
                        wait_before_retry(input, server_name, attempt).await?;
                        try_emit_stage(&input.events, AiRunStage::WaitingModel);
                        continue 'retry;
                    }
                    Some(_) => {
                        let error = message
                            .get("error")
                            .map(|error| format_acp_rpc_error(error, attempt > 0))
                            .unwrap_or_else(|| "ACP prompt 返回未知错误".to_owned());
                        return Err(AiError::AcpFailed {
                            agent: server_name.clone(),
                            reason: error,
                        });
                    }
                    None => {
                        state.usage_result = message.pointer("/result/usage").cloned();
                        break 'retry;
                    }
                }
            }

            dispatch_notification(input, stdin, &message, &mut state, &session_id).await?;
        }
    }

    finalize_acp_turn(input, state).await
}

async fn write_prompt(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    session_id: &str,
    prompt_req_id: i64,
    prompt_blocks: &[Value],
) -> Result<(), AiError> {
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": prompt_req_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": prompt_blocks
            }
        }),
        &input.agent.name,
    )
    .await
}

async fn read_next_line(
    input: &AcpRunInput,
    reader: &mut BufReader<ChildStdout>,
    server_name: &str,
) -> Result<Option<String>, AiError> {
    let next = tokio::select! {
        _ = input.cancel.cancelled() => return Err(AiError::Cancelled),
        result = tokio::time::timeout(
            ACP_TURN_TIMEOUT,
            read_bounded_line(reader, MAX_PROTOCOL_LINE_BYTES),
        ) => {
            result.map_err(|_| AiError::Timeout {
                operation: format!("ACP Agent ({server_name}) 响应"),
                timeout_secs: ACP_TURN_TIMEOUT.as_secs(),
            })?
        }
    };
    next.map_err(|err| AiError::AcpFailed {
        agent: server_name.to_owned(),
        reason: err.to_string(),
    })
}

fn prompt_response_error(message: &Value, state: &AcpTurnState, attempt: usize) -> Option<bool> {
    let error = message.get("error")?;
    Some(!state.has_any_output() && attempt < MAX_RETRIES && is_retryable_acp_error(error))
}

async fn wait_before_retry(
    input: &AcpRunInput,
    server_name: &str,
    attempt: usize,
) -> Result<(), AiError> {
    let wait_secs = 2u64 * attempt as u64;
    log::warn!(
        "ACP Agent（{server_name}）触发上游限流或并发上限，{wait_secs}s 后执行第 {attempt} 次退避重试"
    );
    tokio::select! {
        _ = input.cancel.cancelled() => Err(AiError::Cancelled),
        _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => Ok(()),
    }
}

async fn dispatch_notification(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    message: &Value,
    state: &mut AcpTurnState,
    session_id: &str,
) -> Result<(), AiError> {
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let targets_current_session = notification_targets_session(message, session_id);
    if method == "session/update" {
        if !targets_current_session {
            return Ok(());
        }
        if let Some(params) = message.get("params")
            && let Some(chunk) = parse_acp_update(params)
        {
            handle_acp_update(input, state, chunk).await?;
        }
    } else if method == "session/request_permission"
        && let Some(request_id) = message.get("id").cloned()
    {
        if !targets_current_session {
            // 历史会话或恢复回放的权限请求直接回复取消，禁止进入当前运行审批流。
            let reply = json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "result": { "outcome": { "outcome": "cancelled" } }
            });
            write_json_line(stdin, &reply, &input.agent.name).await?;
            return Ok(());
        }
        handle_acp_permission(input, stdin, message, request_id).await?;
    }
    Ok(())
}

/// 判断通知是否属于当前外部会话；未携带 sessionId 的旧式通知默认属于当前会话。
fn notification_targets_session(message: &Value, session_id: &str) -> bool {
    message
        .pointer("/params/sessionId")
        .and_then(Value::as_str)
        .is_none_or(|id| id == session_id)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::notification_targets_session;

    #[test]
    fn filters_notifications_from_other_sessions_during_resume() {
        let current = json!({"params": {"sessionId": "ext-new"}});
        let stale = json!({"params": {"sessionId": "ext-old"}});
        let legacy = json!({"params": {}});
        assert!(notification_targets_session(&current, "ext-new"));
        assert!(!notification_targets_session(&stale, "ext-new"));
        assert!(notification_targets_session(&legacy, "ext-new"));
    }
}
