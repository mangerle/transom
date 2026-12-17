//! AI 运行调度、快模型挑选与停机清理。

use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AcpAgentConfig, EVENT_CHANNEL_CAPACITY, RunInput, SessionEntry, SessionEntryKind, SessionScope,
    ThinkingEffort,
};
use transom_core::{
    AiAppEvent, AiPromptRequest, AiPromptTargetKind, AiRunState, AiRunStateMachine, AppEvent,
};

use super::context_builder::{ToolContextBuildParams, build_tool_context, emit_run_error};
use super::conversation_prepare::{
    PreparedConversation, entry_images_base64, image_data_urls, prepare_conversation,
    reused_user_text,
};
use super::goals::{BeginRunOutcome, now_epoch_ms};
use super::run::{PumpContext, RunPlan, execute_and_pump};
use super::run_recorder::RunRecorder;
use super::{
    RunResourceGuard, acp, context_builder, credentials::load_provider_api_key, hooks_exec,
    load_and_expand_skills,
};
use crate::controller::state::{ControllerCtx, ControllerState};

/// 从已配置模型中挑选可用的轻量快速模型供 `model_tier = "fast"` 子 Agent 使用。
async fn resolve_fast_subagent_target(
    settings: &transom_ai::AiSettings,
    primary: &transom_ai::ModelTarget,
    ctx: &ControllerCtx,
) -> Option<transom_ai::ModelTarget> {
    let settings = settings.clone();
    let primary = primary.clone();
    let store = ctx.ai_store.clone();
    let secrets = ctx.secret_store.clone();
    tokio::task::spawn_blocking(move || {
        let fast_keywords = ["mini", "flash", "haiku", "lite", "nano", "small"];
        for (prov, model) in settings.models() {
            if model.name == primary.model && prov.base_url == primary.base_url {
                continue;
            }
            let low_id = model.id.to_ascii_lowercase();
            let low_name = model.name.to_ascii_lowercase();
            if fast_keywords
                .iter()
                .any(|keyword| low_id.contains(keyword) || low_name.contains(keyword))
            {
                let key = store
                    .load_provider_api_key(secrets.as_ref(), &prov.id)
                    .ok()
                    .flatten()
                    .map(|secret| secret.to_string())
                    .unwrap_or_default();
                if let Ok(target) = settings.build_target(&model.id, Some(ThinkingEffort::Low), key)
                {
                    return Some(target);
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// 主 Agent 与 ACP 独立运行共用的基础运行环境准备结果。
pub(super) struct PreparedRunBase {
    pub(super) scope: SessionScope,
    pub(super) conversation_id: String,
    pub(super) title: String,
    pub(super) history_branch: Vec<SessionEntry>,
    pub(super) approval_scope: transom_ai::ApprovalScope,
    pub(super) recorder: RunRecorder,
    pub(super) memory: transom_ai::MemorySnapshot,
    pub(super) active_skill_prompt: Option<String>,
    pub(super) effective_prompt: String,
    pub(super) goal_id: Option<String>,
    pub(super) goal_prompt: Option<String>,
    /// 重新生成时复用的既有用户消息；普通提问为 None。
    pub(super) reused_user_entry: Option<SessionEntry>,
    /// 当前会话的资源允许范围（技能/工具/MCP/扩展能力白名单）。
    pub(super) resource_scope: transom_core::AiConversationResourceScope,
    pub(super) available_skills: Vec<transom_ai::SkillSummary>,
    pub(super) resource_guard: RunResourceGuard,
    pub(super) cancel: CancellationToken,
    pub(super) steer_queue: Arc<parking_lot::Mutex<std::collections::VecDeque<String>>>,
    pub(super) event_tx: mpsc::Sender<transom_ai::AgentEvent>,
    pub(super) event_rx: mpsc::Receiver<transom_ai::AgentEvent>,
    pub(super) current_turn_entry_id: Arc<parking_lot::RwLock<Option<String>>>,
}

/// 准备主 Agent 与 ACP 独立运行共用的会话分支、记忆/技能上下文与运行注册状态。
pub(super) async fn prepare_run_base(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    req: &AiPromptRequest,
    model_label: &str,
    disabled_skills: &[String],
    load_memory: bool,
) -> Option<PreparedRunBase> {
    let scope = match req.target_kind {
        AiPromptTargetKind::Global => SessionScope::Global,
        AiPromptTargetKind::Local => SessionScope::Local,
        AiPromptTargetKind::Ssh => match req.session_id {
            Some(sid) => SessionScope::Host(sid.to_string()),
            None => {
                emit_run_error(
                    ctx,
                    req.run_id.clone(),
                    req.conversation_id.clone().unwrap_or_default(),
                    "AI 请求声明跟随 SSH 会话，但缺少会话 ID".to_owned(),
                )
                .await;
                return None;
            }
        },
    };
    let PreparedConversation {
        conversation_id,
        title,
        history_branch,
        reused_user_entry,
    } = match prepare_conversation(ctx, req, &scope, model_label).await {
        Ok(conversation) => conversation,
        Err(err) => {
            emit_run_error(
                ctx,
                req.run_id.clone(),
                req.conversation_id.clone().unwrap_or_default(),
                format!("准备 AI 对话失败: {err}"),
            )
            .await;
            return None;
        }
    };
    let approval_host_id = if matches!(req.target_kind, AiPromptTargetKind::Ssh) {
        req.session_id.map(|session_id| session_id.to_string())
    } else {
        None
    };
    let approval_scope =
        transom_ai::ApprovalScope::new(conversation_id.clone(), approval_host_id, req.protection);
    let recorder = RunRecorder::new(ctx.ai_store.clone(), conversation_id.clone());

    let host_id_str = match req.target_kind {
        AiPromptTargetKind::Ssh => req.session_id.map(|session_id| session_id.to_string()),
        AiPromptTargetKind::Local => Some("local".to_owned()),
        AiPromptTargetKind::Global => None,
    };
    let prompt_for_skills = reused_user_entry
        .as_ref()
        .and_then(reused_user_text)
        .map(str::to_owned)
        .unwrap_or_else(|| req.prompt.clone());
    let disabled = disabled_skills.to_vec();
    let store = ctx.ai_store.clone();
    let scope_conversation_id = conversation_id.clone();
    let prompt_context = tokio::task::spawn_blocking(move || {
        let memory = if load_memory {
            store.load_memory(host_id_str.as_deref())?
        } else {
            transom_ai::MemorySnapshot::default()
        };
        let resource_scope = store
            .load_conversation_resource_scope(&scope_conversation_id)?
            .unwrap_or_default()
            .normalized();
        let (active_skill_prompt, effective_prompt, available_skills) =
            load_and_expand_skills(&store, &prompt_for_skills, &disabled, &resource_scope);
        Ok::<_, transom_ai::AiError>((
            memory,
            active_skill_prompt,
            effective_prompt,
            available_skills,
            resource_scope,
        ))
    })
    .await;
    let (memory, active_skill_prompt, effective_prompt, available_skills, resource_scope) =
        match prompt_context {
            Ok(Ok(context)) => context,
            Ok(Err(err)) => {
                emit_run_error(
                    ctx,
                    req.run_id.clone(),
                    conversation_id,
                    format!("加载 AI 记忆或技能失败: {err}"),
                )
                .await;
                return None;
            }
            Err(err) => {
                emit_run_error(
                    ctx,
                    req.run_id.clone(),
                    conversation_id,
                    format!("AI 启动准备任务异常: {err}"),
                )
                .await;
                return None;
            }
        };

    let (goal_id, goal_prompt) = match ctx
        .goals
        .begin_run(&conversation_id, &req.run_id, now_epoch_ms())
        .await
    {
        BeginRunOutcome::Unbound => (None, None),
        BeginRunOutcome::Attributed { goal_id, prompt } => (Some(goal_id), prompt),
        BeginRunOutcome::Rejected { message } | BeginRunOutcome::Failed { message } => {
            emit_run_error(ctx, req.run_id.clone(), conversation_id, message).await;
            return None;
        }
        BeginRunOutcome::Stopped { goal, message } => {
            if let Err(err) = ctx
                .event_tx
                .send_async(AppEvent::Ai(Box::new(AiAppEvent::GoalUpdated {
                    conversation_id: goal.conversation_id.clone(),
                    goal: Some(*goal),
                })))
                .await
            {
                log::warn!("发送会话目标自动停止通知失败: {err}");
            }
            emit_run_error(ctx, req.run_id.clone(), conversation_id, message).await;
            return None;
        }
    };
    let cancel = CancellationToken::new();
    let steer_queue = Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new()));
    if !state
        .ai
        .run_resources
        .register_run(&req.run_id, cancel.clone(), steer_queue.clone())
    {
        if let Err(err) = ctx.goals.abort_run_start(&req.run_id, now_epoch_ms()).await {
            log::warn!("回滚会话目标预占轮次失败: {err}");
        }
        emit_run_error(
            ctx,
            req.run_id.clone(),
            conversation_id,
            "运行 ID 已存在，拒绝重复启动".to_owned(),
        )
        .await;
        return None;
    }
    let resource_guard = state.ai.run_resources.guard(req.run_id.clone());

    let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
    let current_turn_entry_id = Arc::new(parking_lot::RwLock::new(None));

    Some(PreparedRunBase {
        scope,
        conversation_id,
        title,
        history_branch,
        approval_scope,
        recorder,
        memory,
        active_skill_prompt,
        effective_prompt,
        goal_id,
        goal_prompt,
        reused_user_entry,
        resource_scope,
        available_skills,
        resource_guard,
        cancel,
        steer_queue,
        event_tx,
        event_rx,
        current_turn_entry_id,
    })
}

pub(super) async fn start_ai_run(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    mut req: AiPromptRequest,
) {
    let settings = ctx.ai_config.snapshot();
    *state.ai.execution_mode.write() = settings.execution_mode;
    let execution_mode = state.ai.execution_mode.clone();

    let acp_agent: Option<AcpAgentConfig> = req.acp_agent_id.as_deref().and_then(|wanted| {
        settings
            .acp_agents
            .iter()
            .find(|a| a.id == wanted && a.enabled)
            .cloned()
    });

    if let Some(agent) = acp_agent {
        return acp::start_acp_only_run(state, ctx, req, agent).await;
    }

    let Some((provider, _)) = settings.resolve_model(&req.model_id) else {
        emit_run_error(
            ctx,
            req.run_id,
            req.conversation_id.unwrap_or_default(),
            "尚未配置任何 AI 模型，请先在设置页添加供应商与模型".to_owned(),
        )
        .await;
        return;
    };

    let api_key = match load_provider_api_key(
        ctx.ai_store.clone(),
        ctx.secret_store.clone(),
        provider.id.clone(),
    )
    .await
    {
        Ok(Some(secret)) => secret,
        Ok(None) => String::new(),
        Err(err) => {
            emit_run_error(
                ctx,
                req.run_id,
                req.conversation_id.unwrap_or_default(),
                err,
            )
            .await;
            return;
        }
    };

    let wanted_effort = req.effort.as_deref().and_then(ThinkingEffort::parse);
    let target = match settings.build_target(&req.model_id, wanted_effort, api_key) {
        Ok(t) => t,
        Err(err) => {
            emit_run_error(
                ctx,
                req.run_id,
                req.conversation_id.unwrap_or_default(),
                err.to_string(),
            )
            .await;
            return;
        }
    };

    let Some(base) = prepare_run_base(
        state,
        ctx,
        &req,
        &target.model,
        &settings.disabled_skills,
        true,
    )
    .await
    else {
        return;
    };
    let PreparedRunBase {
        scope,
        conversation_id,
        title,
        mut history_branch,
        approval_scope,
        recorder,
        memory,
        active_skill_prompt,
        effective_prompt,
        goal_id,
        goal_prompt,
        reused_user_entry,
        resource_scope,
        available_skills,
        resource_guard,
        cancel,
        steer_queue,
        event_tx,
        event_rx,
        current_turn_entry_id,
    } = base;

    if let Some((label, content)) = req.attachment_text.take() {
        let parent_id = history_branch.last().map(|e| e.id.clone());
        let attachment =
            SessionEntry::new(parent_id, SessionEntryKind::Attachment { label, content });
        if let Err(err) = recorder
            .append_entry("追加 AI 附件上下文", attachment.clone())
            .await
        {
            emit_run_error(
                ctx,
                req.run_id,
                conversation_id,
                format!("保存 AI 附件上下文失败: {err}"),
            )
            .await;
            return;
        }
        history_branch.push(attachment);
    }

    let fast_target = resolve_fast_subagent_target(&settings, &target, ctx).await;
    let tool_ctx = build_tool_context(
        state,
        ctx,
        ToolContextBuildParams {
            req: &req,
            scope: &scope,
            conversation_id: &conversation_id,
            timeout_secs: settings.command_timeout_secs,
            cancel: cancel.clone(),
            events: event_tx.clone(),
            subagent_cfg: Some(context_builder::SubagentConfig {
                parent_run_id: &req.run_id,
                target: &target,
                fast_target: fast_target.as_ref(),
                memory: &memory,
                response_language: Some(settings.response_language.clone()),
                exec_policy_rules: &settings.exec_policy_rules,
                hooks: &settings.hooks,
                approval_scope: &approval_scope,
                approval_grants: state.ai.approval_grants.clone(),
                execution_mode: execution_mode.clone(),
                goal_id: goal_id.clone(),
                goal_context: goal_prompt.clone(),
                resource_scope: resource_scope.clone(),
            }),
            current_turn_entry_id: current_turn_entry_id.clone(),
            goal_id: goal_id.clone(),
            resource_scope: &resource_scope,
        },
    );
    let host_label = tool_ctx.host_label();
    let images_base64 = if let Some(entry) = &reused_user_entry {
        entry_images_base64(entry)
    } else {
        std::mem::take(&mut req.images_base64)
    };
    let user_images = image_data_urls(&images_base64);
    let hook_executor: Option<Arc<dyn transom_ai::HookExecutor>> = (!settings.hooks.is_empty())
        .then(|| {
            Arc::new(hooks_exec::ControllerHookExecutor {
                rules: settings.hooks.clone(),
                remote_exec: tool_ctx.caps.remote_exec.clone(),
                cancel: cancel.clone(),
            }) as Arc<dyn transom_ai::HookExecutor>
        });
    let input = RunInput {
        target: target.clone(),
        session_cache_key: conversation_id.clone(),
        prompt: effective_prompt,
        images_base64,
        history_branch,
        memory: memory.clone(),
        active_skill_prompt,
        goal_context: goal_prompt,
        available_skills,
        response_language: Some(settings.response_language.clone()),
        execution_mode,
        plan_mode: req.plan_mode,
        exec_policy_rules: settings.exec_policy_rules.clone(),
        approval_scope,
        approval_grants: state.ai.approval_grants.clone(),
        hook_executor: hook_executor.clone(),
        max_turns: settings.max_turns,
        tool_ctx,
        events: event_tx,
        cancel: cancel.clone(),
        steer_queue,
    };
    let preamble_preview = transom_ai::build_run_preamble(&input, None);
    let tools_tokens = transom_ai::estimate_tool_schema_tokens(&input.tool_ctx);

    let history_refs: Vec<&SessionEntry> = input.history_branch.iter().collect();
    let budget_tracker = transom_ai::ContextBudgetTracker::new(
        &preamble_preview,
        &memory,
        &history_refs,
        tools_tokens,
        target.context_window,
    );

    let pump_ctx = PumpContext {
        run_id: req.run_id,
        conversation_id,
        host_label,
        model_name: target.model,
        recorder: recorder.clone(),
        event_tx: ctx.event_tx.clone(),
        run_resources: state.ai.run_resources.clone(),
        goals: ctx.goals.clone(),
        goal_id,
        resource_guard,
        title,
        hook_executor,
        budget_tracker,
        current_turn_entry_id,
        acp_binding: None,
        cancel,
        state_machine: AiRunStateMachine::new(AiRunState::Accepted),
    };

    let plan = RunPlan::rig(input, event_rx, pump_ctx)
        .with_reused_user_entry(reused_user_entry)
        .with_user_images(user_images);
    state.ai.run_set.spawn(execute_and_pump(plan));
}

/// 停机时取消所有在途 AI 运行与反向 MCP 服务并限时等待回收。
pub(in crate::controller) async fn shutdown_ai_runs(state: &mut ControllerState) {
    state.ai.shutdown().await;
}
