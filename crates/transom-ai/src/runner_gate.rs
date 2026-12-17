//! Agent 运行期生命周期钩子 [`Gate`]：Plan 拦截、链式命令策略、生命周期 Hooks 与终端接管。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use rig_agent::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, DispatchAction, DispatchEvent,
    HookContext as RigHookContext, ModelTurnAction, ModelTurnFinished, ObservationAction,
    OutcomeAction, OutcomeEvent, ReasoningDelta, TextDelta,
};
use rig_core::message::AssistantContent;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use transom_core::{AiApprovalDecision, AiRunStage};

use crate::approval_flow::{PolicyApprovalOutcome, PolicyApprovalParams, request_policy_approval};
use crate::hooks::{HookContext, HookEvent, HookExecutor};
use crate::runner::{AgentEvent, HandoffRequest, TurnOutput};
use crate::stage::try_emit_stage;
use crate::tools::bulk::{resolve_bulk_targets, resolve_target};
use crate::tools::{
    ResolvedToolTarget, ToolRiskAssessment, ToolRuntimeContext, assess_tool_call_value,
    target_argument_for_tool,
};
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::exec_policy::{ExecPolicyRule, evaluate_command_chain};
use transom_ai_contracts::policy::{
    CommandPolicyContext, ExecutionMode, HostProtection, PolicyDecision, ToolRisk,
    detect_blocking_command, evaluate_bulk_policy, evaluate_command_policy,
    format_blocking_command_hint,
};

/// 运行期生命周期钩子：取消、Plan 护栏、策略引擎、Hooks 与流式增量转发。
pub(crate) struct Gate {
    pub(crate) events: mpsc::Sender<AgentEvent>,
    pub(crate) tool_ctx: ToolRuntimeContext,
    pub(crate) execution_mode: Arc<RwLock<ExecutionMode>>,
    pub(crate) plan_mode: bool,
    pub(crate) exec_policy_rules: Vec<ExecPolicyRule>,
    pub(crate) approval_scope: ApprovalScope,
    pub(crate) approval_grants: Arc<RwLock<ApprovalGrantStore>>,
    pub(crate) hook_executor: Option<Arc<dyn HookExecutor>>,
    pub(crate) cancel: CancellationToken,
    pub(crate) steer_queue: Arc<Mutex<VecDeque<String>>>,
    pub(crate) call_started: Mutex<Option<Instant>>,
    pub(crate) first_delta: Mutex<Option<Instant>>,
    pub(crate) first_delta_seen: AtomicBool,
    /// 当前模型轮次最近输出的增量类型：0 无、1 思考、2 正文。
    pub(crate) last_delta_stage: AtomicU8,
    pub(crate) visible_output_emitted: Arc<AtomicBool>,
    pub(crate) last_summary: Arc<Mutex<String>>,
}

impl Gate {
    fn mark_delta(&self) {
        self.visible_output_emitted.store(true, Ordering::Release);
        if self.first_delta_seen.load(Ordering::Relaxed) {
            return;
        }
        if !self.first_delta_seen.swap(true, Ordering::AcqRel) {
            *self.first_delta.lock() = Some(Instant::now());
        }
    }

    fn drain_steer_notes(&self) -> Option<String> {
        let mut q = self.steer_queue.lock();
        if q.is_empty() {
            return None;
        }
        let items: Vec<String> = q.drain(..).collect();
        Some(items.join("\n"))
    }
}

impl AgentHook for Gate {
    async fn on_completion_call(
        &self,
        _ctx: &RigHookContext,
        _event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        if self.cancel.is_cancelled() {
            return CompletionCallAction::stop("用户已取消本次提问");
        }
        *self.call_started.lock() = Some(Instant::now());
        *self.first_delta.lock() = None;
        self.first_delta_seen.store(false, Ordering::Release);
        self.last_delta_stage.store(0, Ordering::Release);
        try_emit_stage(&self.events, AiRunStage::WaitingModel);
        CompletionCallAction::continue_run()
    }

    async fn on_text_delta(
        &self,
        _ctx: &RigHookContext,
        delta: TextDelta<'_>,
    ) -> ObservationAction {
        if self.cancel.is_cancelled() {
            return ObservationAction::stop("用户已取消");
        }
        self.mark_delta();
        if self.last_delta_stage.swap(2, Ordering::AcqRel) != 2 {
            try_emit_stage(&self.events, AiRunStage::GeneratingReply);
        }
        if self
            .events
            .send(AgentEvent::TextDelta(delta.delta.to_owned()))
            .await
            .is_err()
        {
            return ObservationAction::stop("事件通道已关闭");
        }
        ObservationAction::continue_run()
    }

    async fn on_reasoning_delta(
        &self,
        _ctx: &RigHookContext,
        delta: ReasoningDelta<'_>,
    ) -> ObservationAction {
        if self.cancel.is_cancelled() {
            return ObservationAction::stop("用户已取消");
        }
        self.mark_delta();
        if self.last_delta_stage.swap(1, Ordering::AcqRel) != 1 {
            try_emit_stage(&self.events, AiRunStage::Thinking);
        }
        if self
            .events
            .send(AgentEvent::ReasoningDelta(delta.delta.to_owned()))
            .await
            .is_err()
        {
            return ObservationAction::stop("事件通道已关闭");
        }
        ObservationAction::continue_run()
    }

    async fn on_model_turn_finished(
        &self,
        _ctx: &RigHookContext,
        event: ModelTurnFinished<'_>,
    ) -> ModelTurnAction {
        let mut reasoning_parts = Vec::new();
        let mut text_parts = Vec::new();
        for item in event.content {
            match item {
                AssistantContent::Reasoning(r) => {
                    if !r.text.trim().is_empty() {
                        reasoning_parts.push(r.text.clone());
                    }
                }
                AssistantContent::Text(t) if !t.text.trim().is_empty() => {
                    text_parts.push(t.text.clone());
                }
                _ => {}
            }
        }
        let call_start = self.call_started.lock().take();
        let first_delta = self.first_delta.lock().take();
        let model_duration_ms = call_start
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0);
        let ttft_ms = call_start
            .zip(first_delta)
            .map(|(s, f)| f.saturating_duration_since(s).as_millis() as u64);
        let elapsed = first_delta.map(|start| start.elapsed());
        let tokens_per_sec = compute_tokens_per_sec(event.usage.output_tokens, elapsed);
        let usage_reported =
            event.usage.input_tokens.is_some() && event.usage.output_tokens.is_some();
        let input_tokens = event.usage.input_tokens.unwrap_or(0);
        let cached_input_tokens = event.usage.cached_input_tokens.unwrap_or(0);
        let output_tokens = event.usage.output_tokens.unwrap_or(0);
        self.visible_output_emitted.store(true, Ordering::Release);
        if self
            .events
            .send(AgentEvent::TurnEnd(TurnOutput {
                reasoning: reasoning_parts.join("\n\n"),
                text: text_parts.join("\n\n"),
                tokens_per_sec,
                input_tokens,
                cached_input_tokens,
                output_tokens,
                model_duration_ms,
                ttft_ms,
                usage_reported,
            }))
            .await
            .is_err()
        {
            return ModelTurnAction::stop("事件通道已关闭");
        }

        if !text_parts.is_empty() {
            *self.last_summary.lock() = text_parts.join("\n").chars().take(240).collect();
        }
        if let Some(steer) = self.drain_steer_notes() {
            return ModelTurnAction::retry_with_feedback(format!(
                "[用户中途引导补充]\n{steer}\n请立即按上述补充调整并继续执行。"
            ));
        }
        ModelTurnAction::continue_run()
    }

    async fn on_outcome(&self, _ctx: &RigHookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if let Some(result) = event.tool_result()
            && let Some(steer) = self.drain_steer_notes()
        {
            let merged = format!(
                "{}\n\n[用户中途引导补充]\n{steer}",
                result.output().as_text().unwrap_or_default()
            );
            return OutcomeAction::rewrite_tool_result(&event, merged);
        }
        OutcomeAction::proceed()
    }

    async fn on_dispatch(&self, _ctx: &RigHookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if self.cancel.is_cancelled() {
            return DispatchAction::stop("用户已取消");
        }
        let Some(tool_name) = event.tool_name() else {
            return DispatchAction::proceed();
        };
        let args_json = event.tool_args().unwrap_or("{}");
        let parsed: serde_json::Value =
            serde_json::from_str(args_json).unwrap_or(serde_json::Value::Null);
        let cmd_str = parsed["command"].as_str();

        if matches!(tool_name, "remote_exec" | "remote_exec_bulk")
            && let Some(cmd) = cmd_str
            && let Some(hit) = detect_blocking_command(cmd)
        {
            return DispatchAction::skip(format_blocking_command_hint(&hit));
        }

        let requested_target = target_argument_for_tool(tool_name, &parsed);
        let target = match self.tool_ctx.resolve_policy_target(requested_target).await {
            Ok(target) => target,
            Err(err) => return DispatchAction::stop(err.to_string()),
        };
        let assessment =
            assess_tool_call_value(tool_name, &parsed, args_json, &self.tool_ctx, &target);
        self.visible_output_emitted.store(true, Ordering::Release);
        if tool_name != "update_plan" {
            try_emit_stage(
                &self.events,
                AiRunStage::ExecutingTool {
                    summary: assessment.summary.title.clone(),
                },
            );
        }

        if let Some(blocked) = self
            .check_preconditions(tool_name, args_json, cmd_str, &assessment)
            .await
        {
            return blocked;
        }

        let decision = self.decide_policy(tool_name, &parsed, cmd_str, &assessment, &target);

        match decision {
            PolicyDecision::Allow => DispatchAction::proceed(),
            PolicyDecision::Deny { reason } => DispatchAction::skip(reason),
            PolicyDecision::RequireApproval => {
                self.await_approval_or_handoff(assessment, cmd_str, &target)
                    .await
            }
        }
    }
}

impl Gate {
    /// 检查 Plan 只读模式硬拦截与 `PreToolUse` 生命周期钩子。
    async fn check_preconditions(
        &self,
        tool_name: &str,
        args_json: &str,
        command: Option<&str>,
        assessment: &ToolRiskAssessment,
    ) -> Option<DispatchAction> {
        if self.plan_mode && matches!(assessment.risk, ToolRisk::Write | ToolRisk::Destructive) {
            return Some(DispatchAction::skip(
                "当前处于只读规划（Plan）模式，已拦截变更操作。请仅执行只读探测，并通过 `update_plan` 输出完整方案等待用户确认后再执行。",
            ));
        }
        if let Some(exec) = &self.hook_executor {
            let hook_ctx = HookContext {
                tool_name: Some(tool_name.to_owned()),
                args_json: Some(args_json.to_owned()),
                command: command.map(str::to_owned),
                target_label: assessment.summary.host_label.clone(),
                tool_ok: None,
                summary: assessment.summary.detail.clone(),
            };
            let outcome = exec.execute(HookEvent::PreToolUse, &hook_ctx).await;
            if let Some(reason) = outcome.blocked_reason {
                return Some(DispatchAction::skip(format!(
                    "PreToolUse 钩子拦截：{reason}"
                )));
            }
        }
        None
    }

    /// 结合命令链策略、批量主机策略与基础保护级别计算最终裁决。
    fn decide_policy(
        &self,
        tool_name: &str,
        parsed: &serde_json::Value,
        cmd_str: Option<&str>,
        assessment: &ToolRiskAssessment,
        target: &ResolvedToolTarget,
    ) -> PolicyDecision {
        let mode = *self.execution_mode.read();
        let command = match tool_name {
            "remote_exec" | "remote_exec_bulk" => cmd_str,
            "compare_hosts" if parsed["kind"].as_str() == Some("command") => {
                parsed["target"].as_str()
            }
            _ => None,
        };

        if tool_name == "remote_exec_bulk" || tool_name == "compare_hosts" {
            let mut effective_risk = assessment.risk;
            if let Some(cmd) = command {
                let grants = self.approval_grants.read();
                let chain = evaluate_command_chain(
                    cmd,
                    &self.exec_policy_rules,
                    &grants,
                    &self.approval_scope,
                );
                if let Some(denied) = chain.denied_reason {
                    return PolicyDecision::Deny { reason: denied };
                }
                if chain.worst_risk > effective_risk {
                    effective_risk = chain.worst_risk;
                }
            }
            let selected = if tool_name == "remote_exec_bulk" {
                resolve_bulk_targets(&self.tool_ctx.bulk_hosts, parsed)
            } else {
                let target_a = parsed["host_a"].as_str().unwrap_or("");
                let target_b = parsed["host_b"].as_str().unwrap_or("");
                resolve_target(&self.tool_ctx.bulk_hosts, target_a).and_then(|target_a| {
                    resolve_target(&self.tool_ctx.bulk_hosts, target_b)
                        .map(|target_b| vec![target_a, target_b])
                })
            };
            let selected = match selected {
                Ok(selected) => selected,
                Err(err) => {
                    return PolicyDecision::Deny {
                        reason: format!("多主机目标解析失败: {err}"),
                    };
                }
            };
            let targets: Vec<HostProtection> =
                selected.iter().map(|target| target.protection).collect();
            return evaluate_bulk_policy(&targets, mode, effective_risk).0;
        }

        let grants = self.approval_grants.read();
        let approval_scope = self
            .approval_scope
            .with_target(target.host_id.clone(), target.protection);
        evaluate_command_policy(&CommandPolicyContext {
            protection: target.protection,
            mode,
            plan_mode: self.plan_mode,
            base_risk: assessment.risk,
            force_confirm: assessment.force_confirm,
            command,
            exec_policy_rules: &self.exec_policy_rules,
            approval_scope: &approval_scope,
            approval_grants: &grants,
        })
    }

    /// 挂起等待用户审批决策；若用户选择移交终端，则进一步等待终端接管结果。
    async fn await_approval_or_handoff(
        &self,
        assessment: ToolRiskAssessment,
        cmd_str: Option<&str>,
        target: &ResolvedToolTarget,
    ) -> DispatchAction {
        let command_preview = cmd_str
            .map(str::to_owned)
            .unwrap_or_else(|| assessment.summary.detail.clone());
        let host_label = assessment.summary.host_label.clone();
        let scope = self
            .approval_scope
            .with_target(target.host_id.clone(), target.protection);

        try_emit_stage(
            &self.events,
            AiRunStage::AwaitingApproval {
                summary: assessment.summary.title.clone(),
            },
        );
        let decision = match request_policy_approval(PolicyApprovalParams {
            events: &self.events,
            cancel: &self.cancel,
            summary: assessment.summary,
            command: cmd_str,
            approval_scope: &scope,
            approval_grants: &self.approval_grants,
            timeout: None,
        })
        .await
        {
            PolicyApprovalOutcome::Decision(decision) => decision,
            PolicyApprovalOutcome::Cancelled => return DispatchAction::stop("用户已取消"),
            PolicyApprovalOutcome::ChannelClosed | PolicyApprovalOutcome::TimedOut => {
                return DispatchAction::stop("审批通道已断开");
            }
        };

        match decision {
            AiApprovalDecision::AllowOnce | AiApprovalDecision::AllowPrefix { .. } => {
                DispatchAction::proceed()
            }
            AiApprovalDecision::RejectWithFeedback { reason } => {
                let note = if reason.trim().is_empty() {
                    "用户拒绝执行该操作，请调整方案或向用户确认后再试。".to_owned()
                } else {
                    format!("用户拒绝了该操作，并附带修改意见：{reason}。请据此调整方案。")
                };
                DispatchAction::skip(note)
            }
            AiApprovalDecision::HandoffToTerminal => {
                self.await_terminal_handoff(host_label, command_preview)
                    .await
            }
        }
    }

    /// 挂起等待用户在交互式终端中手动完成操作并回传结果。
    async fn await_terminal_handoff(
        &self,
        host_label: String,
        command_preview: String,
    ) -> DispatchAction {
        let (htx, hrx) = oneshot::channel();
        if self
            .events
            .send(AgentEvent::TerminalHandoff(HandoffRequest {
                host_label,
                command: command_preview,
                respond: htx,
            }))
            .await
            .is_err()
        {
            return DispatchAction::stop("终端接管通道已关闭");
        }
        let handoff_res = tokio::select! {
            _ = self.cancel.cancelled() => return DispatchAction::stop("用户已取消"),
            res = hrx => res.ok(),
        };
        match handoff_res {
            Some(Ok(Some(out))) if !out.trim().is_empty() => DispatchAction::skip(format!(
                "该步骤已由用户在交互式终端手动完成，终端输出摘要如下：\n{out}\n请基于此结果继续后续步骤，勿重复执行该命令。"
            )),
            Some(Ok(_)) => DispatchAction::skip(
                "该步骤已由用户在交互式终端手动完成，请直接继续后续步骤，勿重复执行该命令。",
            ),
            _ => DispatchAction::skip("用户取消了终端手动接管，请调整方案。"),
        }
    }
}

fn compute_tokens_per_sec(tokens: Option<u64>, elapsed: Option<Duration>) -> Option<f32> {
    let tokens = tokens?;
    let elapsed = elapsed?;
    let secs = elapsed.as_secs_f64();
    if tokens == 0 || secs < 0.05 {
        return None;
    }
    Some((tokens as f64 / secs) as f32)
}
