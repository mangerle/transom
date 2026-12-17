//! AI 运行时事件泵、增量节流合并与 JSONL / 审计落盘。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AcpRunInput, AgentEvent, AiError, ChatRole, ContextBudgetTracker, HookExecutor, RunInput,
    SessionEntry, SessionEntryKind, run_acp_turn,
};
use transom_core::{AiAppEvent, AiRunState, AiRunStateMachine, AppEvent};

mod events;
mod persistence;
mod sink;

use super::event_pump::{AgentFuture, RunFailure, drive_agent_pump};
use super::run_recorder::RunRecorder;
use crate::controller::ai_ops::{AiRunResources, RunResourceGuard};
use events::{emit_run_state, emit_ui_event, transition_run_state};
use sink::MainAgentPumpSink;

/// ACP 会话建立后需要回写对话绑定的信息。
pub(super) struct AcpBindingUpdate {
    pub(super) agent_id: String,
    pub(super) model_id: String,
    pub(super) session_capture: Arc<parking_lot::Mutex<Option<transom_ai::AcpSessionInfo>>>,
}

/// 控制平面启动一次 AI 运行后的事件泵参数。
pub(super) struct PumpContext {
    pub(super) run_id: String,
    pub(super) conversation_id: String,
    pub(super) host_label: String,
    pub(super) model_name: String,
    pub(super) recorder: RunRecorder,
    pub(super) event_tx: flume::Sender<AppEvent>,
    pub(super) run_resources: AiRunResources,
    pub(super) resource_guard: RunResourceGuard,
    pub(super) title: String,
    pub(super) hook_executor: Option<Arc<dyn HookExecutor>>,
    pub(super) budget_tracker: ContextBudgetTracker,
    pub(super) current_turn_entry_id: Arc<parking_lot::RwLock<Option<String>>>,
    pub(super) acp_binding: Option<AcpBindingUpdate>,
    pub(super) cancel: CancellationToken,
    pub(super) state_machine: AiRunStateMachine,
}

/// 单次运行的真实 Agent 驱动。
enum AgentDriver {
    Rig(Box<RunInput>),
    Acp(Box<AcpRunInput>),
}

impl AgentDriver {
    fn into_future(self) -> AgentFuture {
        match self {
            Self::Rig(input) => Box::pin(async move { transom_ai::run(*input).await }),
            Self::Acp(input) => Box::pin(async move { run_acp_turn(*input).await }),
        }
    }
}

/// 公共运行管线所需的完整计划。
pub(super) struct RunPlan {
    ctx: PumpContext,
    driver: AgentDriver,
    user_prompt: String,
    initial_leaf_id: Option<String>,
    event_rx: mpsc::Receiver<AgentEvent>,
}

impl RunPlan {
    /// 使用内置 Rig Agent 构造运行计划。
    pub(super) fn rig(
        driver: RunInput,
        event_rx: mpsc::Receiver<AgentEvent>,
        ctx: PumpContext,
    ) -> Self {
        let initial_leaf_id = driver.history_branch.last().map(|entry| entry.id.clone());
        let user_prompt = driver.prompt.clone();
        Self {
            ctx,
            driver: AgentDriver::Rig(Box::new(driver)),
            user_prompt,
            initial_leaf_id,
            event_rx,
        }
    }

    /// 使用外部 ACP Agent 构造运行计划。
    pub(super) fn acp(
        driver: AcpRunInput,
        user_prompt: String,
        initial_leaf_id: Option<String>,
        event_rx: mpsc::Receiver<AgentEvent>,
        ctx: PumpContext,
    ) -> Self {
        Self {
            ctx,
            driver: AgentDriver::Acp(Box::new(driver)),
            user_prompt,
            initial_leaf_id,
            event_rx,
        }
    }
}

/// 驱动真实 Agent 并同步泵送事件回 UI，同时负责 JSONL 与审计落盘。
pub(super) async fn execute_and_pump(plan: RunPlan) {
    let RunPlan {
        mut ctx,
        driver,
        user_prompt,
        initial_leaf_id,
        event_rx,
    } = plan;
    let mut last_leaf_id = initial_leaf_id;

    // 先落盘用户提问条目
    let user_entry = SessionEntry::new(
        last_leaf_id.clone(),
        SessionEntryKind::Message {
            role: ChatRole::User,
            text: user_prompt,
            images: Vec::new(),
            model: None,
            tokens_per_sec: None,
            usage: None,
        },
    );
    if let Err(err) = ctx
        .recorder
        .append_entry("追加 AI 用户提问", user_entry.clone())
        .await
    {
        finish_with_storage_error(&mut ctx, err.to_string()).await;
        return;
    }
    last_leaf_id = Some(user_entry.id.clone());
    *ctx.current_turn_entry_id.write() = Some(user_entry.id.clone());
    ctx.budget_tracker.record_entry(&user_entry);
    if let Err(err) = ctx
        .event_tx
        .send_async(AppEvent::Ai(Box::new(AiAppEvent::RunStarted {
            run_id: ctx.run_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            title: ctx.title.clone(),
            user_entry_id: user_entry.id.clone(),
        })))
        .await
    {
        log::warn!("发送 AI 运行开始事件失败: {err}");
    }
    emit_run_state(&ctx, AiRunState::Accepted, "发送 AI 运行已接收状态事件").await;
    transition_run_state(&mut ctx, AiRunState::Preparing, "发送 AI 运行准备状态事件").await;

    let runner_cancel = ctx.cancel.clone();
    let runner_future = driver.into_future();

    let mut sink = MainAgentPumpSink::new(ctx, last_leaf_id);
    let runner_failure = drive_agent_pump(
        Some(runner_future),
        event_rx,
        Some(Duration::from_millis(50)),
        "AI 运行任务异常中断",
        &mut sink,
    )
    .await;

    let (mut ctx, last_leaf_id, mut persistence_error) = sink.into_parts();
    let cancel_requested = ctx.cancel.is_cancelled()
        || matches!(&runner_failure, Some(RunFailure::Agent(AiError::Cancelled)));
    if cancel_requested {
        transition_run_state(
            &mut ctx,
            AiRunState::Cancelling,
            "发送 AI 运行停止等待确认状态事件",
        )
        .await;
    } else if runner_failure.is_none() && persistence_error.is_none() {
        match ctx.state_machine.begin_settlement() {
            Ok(true) => {
                emit_run_state(
                    &ctx,
                    AiRunState::AwaitingSettlement,
                    "发送 AI 运行等待结算状态事件",
                )
                .await;
            }
            Ok(false) => {}
            Err(err) => log::warn!("忽略非法 AI 运行结算状态迁移: {err}"),
        }
    }
    if persistence_error.is_none()
        && let Some(acp) = &ctx.acp_binding
    {
        let captured = acp.session_capture.lock().clone();
        if let Some(info) = captured {
            let binding = transom_ai::AcpSessionBinding {
                agent_id: acp.agent_id.clone(),
                external_session_id: info.external_session_id,
                cwd: info.cwd,
                model_id: acp.model_id.clone(),
            };
            if let Err(err) = ctx.recorder.save_acp_binding(binding).await {
                persistence_error = Some(format!("保存 ACP 会话绑定失败: {err}"));
            }
        }
    }

    let had_persistence_error = persistence_error.is_some();
    let finalize_error = ctx
        .recorder
        .finalize(last_leaf_id)
        .await
        .err()
        .map(|err| format!("更新 AI 对话活动叶节点失败: {err}"));
    let cancelled = !had_persistence_error
        && finalize_error.is_none()
        && (runner_cancel.is_cancelled()
            || matches!(&runner_failure, Some(RunFailure::Agent(AiError::Cancelled))));
    let paused = !had_persistence_error
        && finalize_error.is_none()
        && matches!(
            &runner_failure,
            Some(RunFailure::Agent(AiError::MaxTurnsExceeded { .. }))
        );
    let runner_err = persistence_error
        .or(finalize_error)
        .or_else(|| runner_failure.map(|failure| failure.to_string()));
    let terminal = AiRunState::terminal_for(runner_err.as_deref(), cancelled, paused);
    if let Err(err) = ctx.state_machine.transition(terminal) {
        log::warn!("记录 AI 运行终态失败: {err}");
    }
    ctx.resource_guard.finish();
    emit_ui_event(
        &ctx,
        AiAppEvent::RunFinished {
            run_id: ctx.run_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            error: runner_err,
            cancelled,
            paused,
        },
        "发送 AI 运行结束事件",
    )
    .await;
}

async fn finish_with_storage_error(ctx: &mut PumpContext, error: String) {
    if let Err(err) = ctx.state_machine.transition(AiRunState::Failed) {
        log::warn!("记录 AI 运行初始化失败终态失败: {err}");
    }
    ctx.resource_guard.finish();
    events::emit_ui_event(
        ctx,
        AiAppEvent::RunFinished {
            run_id: ctx.run_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            error: Some(format!("初始化 AI 会话记录失败: {error}")),
            cancelled: false,
            paused: false,
        },
        "发送 AI 初始化失败事件",
    )
    .await;
}
