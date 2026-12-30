//! ACP 流式事件处理、统一权限协商与单轮收尾统计。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value as JsonValue;
use serde_json::{Value, json};
use tokio::process::ChildStdin;

use crate::acp::AcpRunInput;
use crate::acp_parse::{AcpStreamChunk, pick_acp_allow_option, write_json_line};
use crate::approval_flow::{PolicyApprovalOutcome, PolicyApprovalParams, request_policy_approval};
use crate::runner::{AgentEvent, TurnOutput};
use crate::stage::try_emit_stage;
use crate::tools::plan::PlanSnapshot;
use crate::tools::{ApprovalSummary, ToolExecutionCard};
use transom_ai_contracts::error::AiError;
use transom_ai_contracts::ids::ToolCallId;
use transom_ai_contracts::policy::{
    EffectPolicyRequest, PolicyDecision, ToolRisk, assess_shell_command, evaluate_effect_policy,
};
use transom_core::AiRunStage;

pub(crate) struct AcpPendingTool {
    pub(crate) started_at: Instant,
    pub(crate) title: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) input_summary: Option<String>,
    pub(crate) output: Option<String>,
}

pub(crate) struct AcpTurnState {
    pub(crate) turn_started: Instant,
    pub(crate) first_delta: Option<Instant>,
    pub(crate) usage_result: Option<JsonValue>,
    pub(crate) text_buf: String,
    pub(crate) reasoning_buf: String,
    pub(crate) pending_tools: HashMap<String, AcpPendingTool>,
    pub(crate) completed_tools: usize,
    /// 本轮最近一次增量类型：0 无、1 思考、2 正文。
    pub(crate) last_delta_stage: u8,
}

impl AcpTurnState {
    pub(crate) fn new() -> Self {
        Self {
            turn_started: Instant::now(),
            first_delta: None,
            usage_result: None,
            text_buf: String::new(),
            reasoning_buf: String::new(),
            pending_tools: HashMap::new(),
            completed_tools: 0,
            last_delta_stage: 0,
        }
    }

    pub(crate) fn reset_for_retry(&mut self) {
        self.text_buf.clear();
        self.reasoning_buf.clear();
        self.pending_tools.clear();
        self.last_delta_stage = 0;
    }

    pub(crate) fn has_any_output(&self) -> bool {
        !self.text_buf.trim().is_empty()
            || !self.reasoning_buf.trim().is_empty()
            || self.completed_tools > 0
    }
}

pub(crate) async fn handle_acp_update(
    input: &AcpRunInput,
    state: &mut AcpTurnState,
    chunk: AcpStreamChunk,
) -> Result<(), AiError> {
    match chunk {
        AcpStreamChunk::Text(t) => {
            state.first_delta.get_or_insert_with(Instant::now);
            state.text_buf.push_str(&t);
            if state.last_delta_stage != 2 {
                state.last_delta_stage = 2;
                try_emit_stage(&input.events, AiRunStage::GeneratingReply);
            }
            input
                .events
                .send(AgentEvent::TextDelta(t))
                .await
                .map_err(|_| acp_event_receiver_closed(input))?;
        }
        AcpStreamChunk::Reasoning(r) => {
            state.first_delta.get_or_insert_with(Instant::now);
            state.reasoning_buf.push_str(&r);
            if state.last_delta_stage != 1 {
                state.last_delta_stage = 1;
                try_emit_stage(&input.events, AiRunStage::Thinking);
            }
            input
                .events
                .send(AgentEvent::ReasoningDelta(r))
                .await
                .map_err(|_| acp_event_receiver_closed(input))?;
        }
        AcpStreamChunk::ToolCallUpdate {
            tool_call_id,
            title,
            kind,
            status,
            input_summary,
            output,
        } => {
            let terminal = status == "completed" || status == "failed";
            let (tool_name, summary, card_output, duration_ms) = {
                let entry = state
                    .pending_tools
                    .entry(tool_call_id.clone())
                    .or_insert_with(|| AcpPendingTool {
                        started_at: Instant::now(),
                        title: None,
                        kind: None,
                        input_summary: None,
                        output: None,
                    });
                if title.is_some() {
                    entry.title = title;
                }
                if kind.is_some() {
                    entry.kind = kind;
                }
                if input_summary.is_some() {
                    entry.input_summary = input_summary;
                }
                if output.is_some() {
                    entry.output = output;
                }
                let tool_name = entry.kind.clone().unwrap_or_else(|| input.agent.id.clone());
                let summary = entry
                    .title
                    .clone()
                    .or_else(|| entry.input_summary.clone())
                    .unwrap_or_else(|| "外部 Agent 工具".to_owned());
                let card_output = entry.output.clone().unwrap_or_else(|| {
                    if terminal {
                        format!("状态: {status}")
                    } else {
                        String::new()
                    }
                });
                (
                    tool_name,
                    summary,
                    card_output,
                    entry.started_at.elapsed().as_millis() as u64,
                )
            };
            if terminal {
                state.completed_tools += 1;
                state.pending_tools.remove(&tool_call_id);
            }
            let card = ToolExecutionCard {
                call_id: ToolCallId::from(tool_call_id.as_str()),
                running: !terminal,
                tool_name,
                host_label: input.agent.name.clone(),
                risk: ToolRisk::Write,
                summary,
                output: card_output,
                ok: if terminal {
                    status == "completed"
                } else {
                    true
                },
                approved: true,
                duration_ms,
                diff_preview: None,
                ..Default::default()
            }
            .sanitized();
            if !terminal {
                try_emit_stage(
                    &input.events,
                    AiRunStage::ExecutingTool {
                        summary: card.summary.clone(),
                    },
                );
            }
            if let Err(err) = input.events.send(AgentEvent::ToolCard(card)).await {
                log::warn!("发送 ACP 工具卡片失败: {err}");
            }
            if terminal {
                state.last_delta_stage = 0;
                try_emit_stage(&input.events, AiRunStage::WaitingModel);
            }
        }
        AcpStreamChunk::Plan(steps) => {
            if let Err(err) = input
                .events
                .send(AgentEvent::Plan(PlanSnapshot {
                    title: None,
                    steps,
                    focus: None,
                }))
                .await
            {
                log::warn!("发送 ACP 计划更新失败: {err}");
            }
        }
    }
    Ok(())
}

fn acp_event_receiver_closed(input: &AcpRunInput) -> AiError {
    AiError::AcpFailed {
        agent: input.agent.name.clone(),
        reason: "ACP 事件接收端已关闭，运行已终止".to_owned(),
    }
}

const ACP_APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);

/// ACP 权限请求的策略评估结果。
struct AcpPermissionAssessment {
    command: Option<String>,
    risk: ToolRisk,
    force_confirm: bool,
    detail: String,
}

/// 从 ACP 的结构化工具输入中提取真实命令。
///
/// `title` 是展示字段，不能作为安全判断依据。优先读取 ACP 的 `rawInput`，
/// 兼容常见的 `input`、`arguments` 和字符串载荷；字段缺失时返回 `None`，
/// 由调用方按工具类型选择 fail-closed 的默认风险。
fn extract_acp_permission_command(msg: &Value) -> Option<String> {
    const COMMAND_POINTERS: [&str; 8] = [
        "/params/toolCall/rawInput/command",
        "/params/toolCall/rawInput/cmd",
        "/params/toolCall/rawInput/shellCommand",
        "/params/toolCall/rawInput/input",
        "/params/toolCall/input/command",
        "/params/toolCall/input/cmd",
        "/params/toolCall/arguments/command",
        "/params/toolCall/arguments/cmd",
    ];
    for pointer in COMMAND_POINTERS {
        if let Some(command) = msg
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(command.to_owned());
        }
    }
    for pointer in [
        "/params/toolCall/rawInput",
        "/params/toolCall/input",
        "/params/toolCall/arguments",
    ] {
        if let Some(command) = msg
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(command.to_owned());
        }
    }
    None
}

/// 根据真实命令和 ACP 工具类型生成权限请求的风险快照。
fn assess_acp_permission(msg: &Value) -> AcpPermissionAssessment {
    let title = msg
        .pointer("/params/toolCall/title")
        .and_then(Value::as_str)
        .unwrap_or("外部 ACP 工具调用请求")
        .trim()
        .to_owned();
    let tool_kind = msg
        .pointer("/params/toolCall/kind")
        .and_then(Value::as_str)
        .unwrap_or("");
    let command = extract_acp_permission_command(msg);
    let (risk, force_confirm) = match command.as_deref() {
        Some(command) => {
            let assessment = assess_shell_command(command);
            (assessment.risk, assessment.requires_confirmation)
        }
        None if matches!(tool_kind, "read" | "search" | "fetch") => (ToolRisk::SafeRead, false),
        None => (ToolRisk::Write, true),
    };
    AcpPermissionAssessment {
        detail: command.as_deref().unwrap_or(&title).to_owned(),
        command,
        risk,
        force_confirm,
    }
}

pub(crate) async fn handle_acp_permission(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    msg: &Value,
    req_id: Value,
) -> Result<(), AiError> {
    let assessment = assess_acp_permission(msg);
    let option_id = pick_acp_allow_option(msg.pointer("/params/options"));
    let mode = *input.execution_mode.read();
    let decision = {
        let grants = input.approval_grants.read();
        evaluate_effect_policy(EffectPolicyRequest {
            protection: input.protection,
            mode,
            plan_mode: input.plan_mode,
            base_risk: assessment.risk,
            force_confirm: assessment.force_confirm,
            command: assessment.command.as_deref(),
            exec_policy_rules: &input.exec_policy_rules,
            approval_scope: &input.approval_scope,
            approval_grants: &grants,
            bulk_protections: None,
            ask_wins_over_allow_all: false,
        })
        .decision
    };
    let approved = match decision {
        PolicyDecision::Allow => true,
        PolicyDecision::Deny { .. } => false,
        PolicyDecision::RequireApproval => {
            let summary = ApprovalSummary {
                tool_name: format!("acp:{}", input.agent.id),
                host_label: input.agent.name.clone(),
                protection: input.protection,
                risk: assessment.risk,
                title: format!("{} 请求执行权限", input.agent.name),
                detail: assessment.detail,
                diff_preview: None,
                requires_fresh_approval: false,
            };
            try_emit_stage(
                &input.events,
                AiRunStage::AwaitingApproval {
                    summary: summary.title.clone(),
                },
            );
            match request_policy_approval(PolicyApprovalParams {
                events: &input.events,
                cancel: &input.cancel,
                summary,
                command: assessment.command.as_deref(),
                approval_scope: &input.approval_scope,
                approval_grants: &input.approval_grants,
                timeout: Some(ACP_APPROVAL_TIMEOUT),
            })
            .await
            {
                PolicyApprovalOutcome::Decision(
                    transom_core::AiApprovalDecision::AllowOnce
                    | transom_core::AiApprovalDecision::AllowPrefix { .. },
                ) => true,
                PolicyApprovalOutcome::Decision(_) => false,
                PolicyApprovalOutcome::Cancelled => return Err(AiError::Cancelled),
                PolicyApprovalOutcome::TimedOut => {
                    log::warn!(
                        "ACP Agent（{}）权限请求等待用户确认超时（{} 秒）",
                        input.agent.name,
                        ACP_APPROVAL_TIMEOUT.as_secs()
                    );
                    false
                }
                PolicyApprovalOutcome::ChannelClosed => {
                    return Err(AiError::AcpFailed {
                        agent: input.agent.name.clone(),
                        reason: "无法把 ACP 权限请求发送到界面: 事件通道已关闭".to_owned(),
                    });
                }
            }
        }
    };
    let selected_option = if approved { option_id } else { None };
    if approved && selected_option.is_none() {
        log::warn!(
            "ACP Agent（{}）权限请求缺少可用的 allow_once/allow_always 选项，已回复取消而不是猜测选项 ID",
            input.agent.name
        );
    }
    let reply = if let Some(option_id) = selected_option {
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "outcome": { "outcome": "selected", "optionId": option_id } }
        })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": { "outcome": { "outcome": "cancelled" } }
        })
    };
    write_json_line(stdin, &reply, &input.agent.name).await
}

pub(crate) async fn finalize_acp_turn(
    input: &AcpRunInput,
    state: AcpTurnState,
) -> Result<(), AiError> {
    if !state.has_any_output() {
        return Err(AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "外部 Agent 未返回任何内容（可能是命令无法识别或模型端无响应）".to_owned(),
        });
    }

    let model_duration_ms = state.turn_started.elapsed().as_millis() as u64;
    let ttft_ms = state
        .first_delta
        .map(|f| f.saturating_duration_since(state.turn_started).as_millis() as u64);
    let est_in = u64::from(crate::compaction::estimate_tokens(&input.prompt)).max(1);
    let est_out = u64::from(crate::compaction::estimate_tokens(&format!(
        "{}{}",
        state.text_buf, state.reasoning_buf
    )))
    .max(1);
    let reported = state.usage_result.as_ref().and_then(|usage| {
        let input = usage
            .get("inputTokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64)?;
        let output = usage
            .get("outputTokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64)?;
        let cached = usage
            .get("cachedReadTokens")
            .or_else(|| usage.get("cached_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        Some((input, cached, output))
    });
    let (input_tokens, cached_input_tokens, output_tokens, usage_reported) = match reported {
        Some((input, cached, output)) => (input, cached, output, true),
        None => (est_in, 0, est_out, false),
    };
    let stream_secs = state
        .first_delta
        .map(|f| f.elapsed().as_secs_f32())
        .unwrap_or_else(|| (model_duration_ms as f32) / 1000.0);
    let tokens_per_sec = (stream_secs > 0.05).then_some((output_tokens as f32) / stream_secs);

    input
        .events
        .send(AgentEvent::TurnEnd(TurnOutput {
            reasoning: state.reasoning_buf,
            text: state.text_buf,
            tokens_per_sec,
            input_tokens,
            cached_input_tokens,
            output_tokens,
            model_duration_ms,
            ttft_ms,
            usage_reported,
        }))
        .await
        .map_err(|_| acp_event_receiver_closed(input))?;
    Ok(())
}

#[cfg(test)]
#[path = "acp_handlers_tests.rs"]
mod tests;
