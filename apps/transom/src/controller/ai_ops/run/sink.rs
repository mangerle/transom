//! 主 Agent 有序事件消费与 UI 事件映射。

use std::time::Instant;

use async_trait::async_trait;
use uuid::Uuid;

use transom_ai::{AgentEvent, ApprovalRequestId, PlanStepStatus, RunJournalEventKind, ToolRisk};
use transom_core::{AiAppEvent, AiApprovalDto, AiPlanDto, AiPlanStepDto, AiPlanStepStatus};

use super::PumpContext;
use super::events::{apply_stage_run_state, emit_ui_event, flush_deltas, mark_run_running};
use super::journal::RunJournalTracker;
use super::persistence::{handle_tool_card, handle_turn_end};
use crate::controller::ai_ops::event_pump::AgentPumpSink;
use crate::controller::ai_ops::goals::now_epoch_ms;

pub(super) struct SinkParts {
    pub(super) ctx: PumpContext,
    pub(super) last_leaf_id: Option<String>,
    pub(super) persistence_error: Option<String>,
    pub(super) journal: RunJournalTracker,
    pub(super) last_output: Option<(String, Option<String>)>,
}

pub(super) struct MainAgentPumpSink {
    ctx: PumpContext,
    last_leaf_id: Option<String>,
    text_buf: String,
    reasoning_buf: String,
    persistence_error: Option<String>,
    journal: RunJournalTracker,
    last_output: Option<(String, Option<String>)>,
}

impl MainAgentPumpSink {
    pub(super) fn new(ctx: PumpContext, last_leaf_id: Option<String>) -> Self {
        let journal = RunJournalTracker::new(
            ctx.recorder.clone(),
            ctx.run_id.clone(),
            ctx.conversation_id.clone(),
            ctx.model_name.clone(),
            last_leaf_id.clone(),
        );
        Self {
            ctx,
            last_leaf_id,
            text_buf: String::new(),
            reasoning_buf: String::new(),
            persistence_error: None,
            journal,
            last_output: None,
        }
    }

    pub(super) fn into_parts(self) -> SinkParts {
        SinkParts {
            ctx: self.ctx,
            last_leaf_id: self.last_leaf_id,
            persistence_error: self.persistence_error,
            journal: self.journal,
            last_output: self.last_output,
        }
    }

    pub(super) async fn start_journal(&mut self) {
        if let Err(err) = self.journal.start().await {
            self.fail_persistence(format!("初始化 AI 运行检查点失败: {err}"));
        }
    }

    async fn flush_journal(&mut self) {
        if let Err(err) = self.journal.flush().await {
            self.fail_persistence(format!("写入 AI 运行检查点失败: {err}"));
        }
    }

    fn fail_persistence(&mut self, message: String) {
        self.persistence_error = Some(message);
        self.ctx.cancel.cancel();
    }
}

#[async_trait]
impl AgentPumpSink for MainAgentPumpSink {
    async fn on_tick(&mut self) {
        flush_deltas(&self.ctx, &mut self.text_buf, &mut self.reasoning_buf).await;
        if self.journal.checkpoint_due(Instant::now()) {
            self.flush_journal().await;
        }
    }

    async fn on_event(&mut self, event: AgentEvent) {
        if matches!(
            &event,
            AgentEvent::TextDelta(_)
                | AgentEvent::ReasoningDelta(_)
                | AgentEvent::TurnEnd(_)
                | AgentEvent::ToolCard(_)
                | AgentEvent::Plan(_)
                | AgentEvent::Approval(_)
                | AgentEvent::TerminalHandoff(_)
        ) {
            mark_run_running(&mut self.ctx, "发送 AI 运行执行状态事件").await;
        }
        match event {
            AgentEvent::TextDelta(delta) => {
                self.journal.record_text(&delta);
                self.text_buf.push_str(&delta);
            }
            AgentEvent::ReasoningDelta(delta) => {
                self.journal.record_reasoning(&delta);
                self.reasoning_buf.push_str(&delta);
            }
            AgentEvent::ToolCard(card) => {
                let running = card.running;
                if !running {
                    self.ctx
                        .goals
                        .record_tool_call_for_run(&self.ctx.run_id, now_epoch_ms())
                        .await;
                }
                let call_id = card.call_id.to_string();
                let tool_name = card.tool_name.clone();
                let summary = card.summary.clone();
                let ok = card.ok;
                if let Err(err) =
                    handle_tool_card(&mut self.ctx, &mut self.last_leaf_id, card).await
                {
                    self.fail_persistence(format!("写入 AI 工具会话记录失败: {err}"));
                } else {
                    self.journal.record_event(if running {
                        RunJournalEventKind::ToolStarted {
                            call_id,
                            tool_name,
                            summary,
                        }
                    } else {
                        RunJournalEventKind::ToolFinished { call_id, ok }
                    });
                    if !running {
                        self.journal.set_parent(self.last_leaf_id.clone());
                    }
                    self.flush_journal().await;
                }
            }
            AgentEvent::Plan(plan) => {
                emit_ui_event(
                    &self.ctx,
                    AiAppEvent::PlanUpdated {
                        run_id: self.ctx.run_id.clone(),
                        conversation_id: self.ctx.conversation_id.clone(),
                        plan: to_plan_dto(plan),
                    },
                    "发送 AI 计划更新事件",
                )
                .await;
            }
            AgentEvent::Stage(stage) => {
                apply_stage_run_state(&mut self.ctx, &stage, "发送 AI 运行阶段状态事件").await;
                emit_ui_event(
                    &self.ctx,
                    AiAppEvent::StageChanged {
                        run_id: self.ctx.run_id.clone(),
                        conversation_id: self.ctx.conversation_id.clone(),
                        stage,
                    },
                    "发送 AI 运行阶段事件",
                )
                .await;
            }
            AgentEvent::TurnEnd(turn) => {
                flush_deltas(&self.ctx, &mut self.text_buf, &mut self.reasoning_buf).await;
                let output_text = turn.text.clone();
                if let Err(err) = handle_turn_end(&mut self.ctx, &mut self.last_leaf_id, turn).await
                {
                    self.fail_persistence(format!("写入 AI 轮次会话记录失败: {err}"));
                } else {
                    if !output_text.trim().is_empty() {
                        self.last_output = Some((output_text, self.last_leaf_id.clone()));
                    }
                    self.journal.reset_after_turn(self.last_leaf_id.clone());
                    self.flush_journal().await;
                }
            }
            AgentEvent::Approval(req) => {
                flush_deltas(&self.ctx, &mut self.text_buf, &mut self.reasoning_buf).await;
                self.ctx
                    .goals
                    .record_approval_for_run(&self.ctx.run_id, now_epoch_ms())
                    .await;
                let request_id = Uuid::new_v4().to_string();
                let permission_summary = req.summary.title.clone();
                let run_generation = self.ctx.run_resources.generation_for(&self.ctx.run_id);
                self.ctx.run_resources.register_approval(
                    Some(&self.ctx.run_id),
                    run_generation,
                    ApprovalRequestId::from(request_id.as_str()),
                    req.respond,
                );
                self.journal
                    .record_event(RunJournalEventKind::PermissionRequested {
                        summary: permission_summary,
                    });
                self.flush_journal().await;
                let dto = AiApprovalDto {
                    request_id,
                    run_generation,
                    goal_id: self.ctx.goal_id.clone(),
                    owner_run_id: self.ctx.run_id.clone(),
                    conversation_id: Some(self.ctx.conversation_id.clone()),
                    run_id: self.ctx.run_id.clone(),
                    tool_name: req.summary.tool_name,
                    host_label: req.summary.host_label,
                    protection: req.summary.protection,
                    risk_label: req.summary.risk.label().to_owned(),
                    is_destructive: req.summary.risk == ToolRisk::Destructive,
                    title: req.summary.title,
                    detail: req.summary.detail,
                    diff_preview: req.summary.diff_preview,
                    requires_fresh_approval: req.summary.requires_fresh_approval,
                    suggested_prefix: req.suggested_prefix,
                    impact_note: req.impact_note,
                };
                emit_ui_event(
                    &self.ctx,
                    AiAppEvent::ApprovalRequested(dto),
                    "发送 AI 审批请求事件",
                )
                .await;
            }
            AgentEvent::AcpSessionEstablished(info) => {
                let binding =
                    self.ctx
                        .acp_binding
                        .as_ref()
                        .map(|acp| transom_ai::AcpSessionBinding {
                            agent_id: acp.agent_id.clone(),
                            external_session_id: info.external_session_id,
                            cwd: info.cwd,
                            model_id: acp.model_id.clone(),
                        });
                if let Some(binding) = binding
                    && let Err(err) = self.ctx.recorder.save_acp_binding(binding).await
                {
                    self.fail_persistence(format!("保存 ACP 会话绑定失败: {err}"));
                }
            }
            AgentEvent::TerminalHandoff(req) => {
                flush_deltas(&self.ctx, &mut self.text_buf, &mut self.reasoning_buf).await;
                self.ctx
                    .run_resources
                    .register_handoff(&self.ctx.run_id, req.respond);
                emit_ui_event(
                    &self.ctx,
                    AiAppEvent::TerminalHandoffRequested {
                        run_id: self.ctx.run_id.clone(),
                        host_label: req.host_label,
                        command: req.command,
                    },
                    "发送 AI 终端接管事件",
                )
                .await;
            }
        }
    }
}

fn to_plan_dto(plan: transom_ai::PlanSnapshot) -> AiPlanDto {
    AiPlanDto {
        title: plan.title,
        focus: plan.focus,
        steps: plan
            .steps
            .into_iter()
            .map(|s| AiPlanStepDto {
                text: s.text,
                status: match s.status {
                    PlanStepStatus::Pending => AiPlanStepStatus::Pending,
                    PlanStepStatus::InProgress => AiPlanStepStatus::InProgress,
                    PlanStepStatus::Done => AiPlanStepStatus::Done,
                    PlanStepStatus::Failed => AiPlanStepStatus::Failed,
                },
            })
            .collect(),
    }
}
