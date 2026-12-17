//! AI 运行时事件泵、增量节流合并与 JSONL / 审计落盘。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AcpConnection, AcpRunInput, AgentEvent, AiError, ChatRole, ContextBudgetTracker, RunInput,
    SessionEntry, SessionEntryKind, run_acp_turn_on_connection,
};
use transom_core::{AiAppEvent, AiRunState, AiRunStateMachine, AppEvent};

mod events;
mod journal;
mod persistence;
mod sink;

use super::event_pump::{AgentFuture, RunFailure, drive_agent_pump};
use super::goals::{AiGoalService, now_epoch_ms};
use super::run_recorder::RunRecorder;
use crate::controller::ai_ops::{AiRunResources, RunResourceGuard};
use events::{emit_run_state, emit_ui_event, transition_run_state};
use sink::{MainAgentPumpSink, SinkParts};

/// ACP 会话建立后需要回写对话绑定的稳定元信息。
pub(super) struct AcpBindingUpdate {
    pub(super) agent_id: String,
    pub(super) model_id: String,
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
    /// 会话目标服务：用于归属运行、累计工具/审批统计与结束结算。
    pub(super) goals: AiGoalService,
    /// 本次运行归属的会话目标 ID；未绑定或目标已结束时为空。
    pub(super) goal_id: Option<String>,
    pub(super) resource_guard: RunResourceGuard,
    pub(super) title: String,
    pub(super) budget_tracker: ContextBudgetTracker,
    pub(super) current_turn_entry_id: Arc<parking_lot::RwLock<Option<String>>>,
    pub(super) acp_binding: Option<AcpBindingUpdate>,
    pub(super) cancel: CancellationToken,
    pub(super) state_machine: AiRunStateMachine,
}

/// 单次运行的真实 Agent 驱动。
enum AgentDriver {
    Rig(Box<RunInput>),
    Acp(Box<AcpRunInput>, Arc<tokio::sync::Mutex<AcpConnection>>),
}

impl AgentDriver {
    fn into_future(self) -> AgentFuture {
        match self {
            Self::Rig(input) => Box::pin(async move { transom_ai::run_prepared(*input).await }),
            Self::Acp(input, connection) => Box::pin(async move {
                let mut connection = connection.lock().await;
                run_acp_turn_on_connection(*input, &mut connection).await
            }),
        }
    }
}

/// 公共运行管线所需的完整计划。
pub(super) struct RunPlan {
    ctx: PumpContext,
    driver: AgentDriver,
    user_prompt: String,
    user_images: Vec<String>,
    reused_user_entry: Option<SessionEntry>,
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
            user_images: Vec::new(),
            reused_user_entry: None,
            initial_leaf_id,
            event_rx,
        }
    }

    /// 使用外部 ACP Agent 构造运行计划。
    pub(super) fn acp(
        driver: AcpRunInput,
        connection: Arc<tokio::sync::Mutex<AcpConnection>>,
        user_prompt: String,
        initial_leaf_id: Option<String>,
        event_rx: mpsc::Receiver<AgentEvent>,
        ctx: PumpContext,
    ) -> Self {
        Self {
            ctx,
            driver: AgentDriver::Acp(Box::new(driver), connection),
            user_prompt,
            user_images: Vec::new(),
            reused_user_entry: None,
            initial_leaf_id,
            event_rx,
        }
    }

    /// 重新生成回答时复用既有用户消息，不重复追加用户条目并把新分支挂在其下。
    pub(super) fn with_reused_user_entry(mut self, entry: Option<SessionEntry>) -> Self {
        if let Some(entry) = &entry {
            self.initial_leaf_id = Some(entry.id.clone());
        }
        self.reused_user_entry = entry;
        self
    }

    /// 设置新建用户消息时持久化的图片 Data URL 列表。
    pub(super) fn with_user_images(mut self, images: Vec<String>) -> Self {
        self.user_images = images;
        self
    }
}

/// 驱动真实 Agent 并同步泵送事件回 UI，同时负责 JSONL 与审计落盘。
pub(super) async fn execute_and_pump(plan: RunPlan) {
    let RunPlan {
        mut ctx,
        driver,
        user_prompt,
        user_images,
        reused_user_entry,
        initial_leaf_id,
        event_rx,
    } = plan;
    let mut last_leaf_id = initial_leaf_id;

    // 先落盘用户提问条目；重新生成时复用既有用户消息，仅把新回复写入其下的新分支。
    let user_entry_id = if let Some(existing) = reused_user_entry {
        let id = existing.id.clone();
        last_leaf_id = Some(id.clone());
        *ctx.current_turn_entry_id.write() = Some(id.clone());
        ctx.budget_tracker.record_entry(&existing);
        id
    } else {
        let user_entry = SessionEntry::new(
            last_leaf_id.clone(),
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: user_prompt,
                images: user_images,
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
        user_entry.id.clone()
    };
    if let Err(err) = ctx
        .event_tx
        .send_async(AppEvent::Ai(Box::new(AiAppEvent::RunStarted {
            run_id: ctx.run_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            title: ctx.title.clone(),
            user_entry_id,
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
    sink.start_journal().await;
    let runner_failure = drive_agent_pump(
        Some(runner_future),
        event_rx,
        Some(Duration::from_millis(50)),
        "AI 运行任务异常中断",
        &mut sink,
    )
    .await;

    let SinkParts {
        mut ctx,
        last_leaf_id,
        mut persistence_error,
        mut journal,
        last_output,
    } = sink.into_parts();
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
    if !cancel_requested
        && runner_failure.is_none()
        && persistence_error.is_none()
        && let Err(err) = journal.mark_settlement().await
    {
        persistence_error = Some(format!("写入 AI 运行结算检查点失败: {err}"));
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
    if let Err(err) = journal.clear().await {
        log::warn!(
            "清理 AI 运行检查点失败（run_id: {}）: {err}",
            journal.run_id()
        );
    }
    settle_goal_run(&ctx, last_output).await;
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

/// 运行结束时结算会话目标轮次与预算，并同步最新目标快照给界面。
async fn settle_goal_run(ctx: &PumpContext, last_output: Option<(String, Option<String>)>) {
    match ctx
        .goals
        .finish_run_with_checkpoint(&ctx.run_id, now_epoch_ms(), last_output)
        .await
    {
        Ok(Some(goal)) => {
            emit_ui_event(
                ctx,
                AiAppEvent::GoalUpdated {
                    conversation_id: goal.conversation_id.clone(),
                    goal: Some(goal),
                },
                "发送会话目标更新事件",
            )
            .await;
        }
        Ok(None) => {}
        Err(error) => {
            log::warn!("结算会话目标失败（run_id: {}）: {error}", ctx.run_id);
            emit_ui_event(
                ctx,
                AiAppEvent::GoalActionFailed {
                    conversation_id: Some(ctx.conversation_id.clone()),
                    error: format!("结算会话目标失败: {error}"),
                },
                "发送会话目标结算失败事件",
            )
            .await;
        }
    }
}

async fn finish_with_storage_error(ctx: &mut PumpContext, error: String) {
    if let Err(err) = ctx.state_machine.transition(AiRunState::Failed) {
        log::warn!("记录 AI 运行初始化失败终态失败: {err}");
    }
    settle_goal_run(ctx, None).await;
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
