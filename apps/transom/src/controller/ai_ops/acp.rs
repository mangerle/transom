//! 控制平面 ACP 外部 Agent 独立调度与模型探测辅助。

use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AcpAgentConfig, AcpRunInput, AcpSessionBinding, AcpSessionResume, ProviderProtocol,
    default_acp_presets, discover_models, language_instruction, probe_acp_models,
    test_provider_connection,
};
use transom_core::{AiAppEvent, AiPromptRequest, AiRunState, AiRunStateMachine};
use transom_store::AiStore;

use super::build_tool_context;
use super::context_builder::ToolContextBuildParams;
use super::conversation_prepare::{entry_images_base64, image_data_urls};
use super::credentials::load_provider_api_key;
use super::dispatch::{PreparedRunBase, prepare_run_base};
use super::process::{MAX_PROCESS_CAPTURE_BYTES, capture_command_output};
use super::run::{AcpBindingUpdate, PumpContext, RunPlan, execute_and_pump};
use crate::controller::state::{ControllerCtx, ControllerState};

pub(super) fn parse_protocol(raw: &str) -> ProviderProtocol {
    match raw.trim().to_ascii_lowercase().as_str() {
        "anthropic" => ProviderProtocol::Anthropic,
        "responses" => ProviderProtocol::OpenAiResponses,
        _ => ProviderProtocol::OpenAi,
    }
}

/// 供应商连通性与模型发现参数。
pub(super) struct ConnectionProbeParams {
    pub(super) request_id: String,
    pub(super) provider_id: Option<String>,
    pub(super) protocol: String,
    pub(super) base_url: String,
    pub(super) api_key: String,
}

async fn resolve_probe_api_key(
    store: std::sync::Arc<transom_store::AiStore>,
    secrets: std::sync::Arc<dyn transom_core::SecretStore>,
    typed: String,
    provider_id: Option<String>,
) -> Result<String, String> {
    if !typed.trim().is_empty() {
        return Ok(typed);
    }
    let Some(provider_id) = provider_id else {
        return Ok(String::new());
    };
    load_provider_api_key(store, secrets, provider_id)
        .await
        .map(|value| value.unwrap_or_default())
}

pub(super) fn spawn_discover_models(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    params: ConnectionProbeParams,
) {
    let proto = parse_protocol(&params.protocol);
    let event_tx = ctx.event_tx.clone();
    let store = ctx.ai_store.clone();
    let secrets = ctx.secret_store.clone();
    state.ai.run_set.spawn(async move {
        let api_key =
            match resolve_probe_api_key(store, secrets, params.api_key, params.provider_id).await {
                Ok(api_key) => api_key,
                Err(error) => {
                    super::send_ai_event(
                        &event_tx,
                        AiAppEvent::ModelsDiscovered {
                            request_id: params.request_id,
                            models: Vec::new(),
                            error: Some(error),
                        },
                        "模型发现凭据读取失败",
                    )
                    .await;
                    return;
                }
            };
        let event = match discover_models(proto, &params.base_url, &api_key).await {
            Ok(models) => AiAppEvent::ModelsDiscovered {
                request_id: params.request_id,
                models: models
                    .into_iter()
                    .map(|model| (model.id, model.context_window))
                    .collect(),
                error: None,
            },
            Err(error) => AiAppEvent::ModelsDiscovered {
                request_id: params.request_id,
                models: Vec::new(),
                error: Some(error.to_string()),
            },
        };
        super::send_ai_event(&event_tx, event, "模型发现结果").await;
    });
}

pub(super) fn spawn_test_connection(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    params: ConnectionProbeParams,
) {
    let proto = parse_protocol(&params.protocol);
    let event_tx = ctx.event_tx.clone();
    let store = ctx.ai_store.clone();
    let secrets = ctx.secret_store.clone();
    state.ai.run_set.spawn(async move {
        let api_key =
            match resolve_probe_api_key(store, secrets, params.api_key, params.provider_id).await {
                Ok(api_key) => api_key,
                Err(error) => {
                    super::send_ai_event(
                        &event_tx,
                        AiAppEvent::ConnectionTested {
                            request_id: params.request_id,
                            ok: false,
                            detail: error,
                        },
                        "连接测试凭据读取失败",
                    )
                    .await;
                    return;
                }
            };
        let event = match test_provider_connection(proto, &params.base_url, &api_key).await {
            Ok(result) => AiAppEvent::ConnectionTested {
                request_id: params.request_id,
                ok: true,
                detail: result.detail,
            },
            Err(error) => AiAppEvent::ConnectionTested {
                request_id: params.request_id,
                ok: false,
                detail: error.to_string(),
            },
        };
        super::send_ai_event(&event_tx, event, "供应商连通性测试结果").await;
    });
}

pub(super) async fn start_acp_only_run(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    mut req: AiPromptRequest,
    agent: AcpAgentConfig,
) {
    let settings = ctx.ai_config.snapshot();
    let Some(base) = prepare_run_base(
        state,
        ctx,
        &req,
        &agent.name,
        &settings.disabled_skills,
        false,
    )
    .await
    else {
        return;
    };
    let PreparedRunBase {
        scope,
        conversation_id,
        title,
        history_branch,
        approval_scope,
        recorder,
        active_skill_prompt,
        mut effective_prompt,
        goal_id,
        goal_prompt,
        reused_user_entry,
        resource_scope,
        resource_guard,
        cancel,
        steer_queue: _,
        event_tx,
        event_rx,
        current_turn_entry_id,
        ..
    } = base;

    let (tool_ctx, _hook_executor) = build_tool_context(
        state,
        ctx,
        ToolContextBuildParams {
            req: &req,
            scope: &scope,
            conversation_id: &conversation_id,
            timeout_secs: 60,
            cancel: cancel.clone(),
            events: event_tx.clone(),
            subagent_cfg: None,
            current_turn_entry_id: current_turn_entry_id.clone(),
            goal_id: goal_id.clone(),
            resource_scope: &resource_scope,
            hook_rules: &[],
        },
    );
    let host_label = tool_ctx.host_label();
    let effective_model = req
        .model_id
        .strip_prefix("acp:")
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| agent.default_model.clone());
    let model_name = if effective_model.is_empty() {
        agent.name.clone()
    } else {
        effective_model.clone()
    };
    *state.ai.execution_mode.write() = settings.execution_mode;
    let execution_mode = state.ai.execution_mode.clone();
    let prompt_for_record = effective_prompt.clone();
    if let Some(instruction) = language_instruction(&settings.response_language) {
        effective_prompt = format!("[语言要求] {instruction}\n\n{effective_prompt}");
    }
    if let Some(skill_body) = active_skill_prompt.as_deref() {
        effective_prompt = format!("{skill_body}\n\n用户请求：\n{effective_prompt}");
    }
    if let Some(goal_block) = goal_prompt.as_deref() {
        effective_prompt = format!("{goal_block}\n\n{effective_prompt}");
    }
    if let Some((label, content)) = req.attachment_text.take() {
        effective_prompt.push_str(&format!("\n\n[附件: {label}]\n{content}"));
    }
    let extra_mcp_servers: Vec<transom_ai::AiMcpServerConfig> = settings
        .mcp_servers
        .iter()
        .filter(|server| server.enabled && resource_scope.allows_mcp(&server.id))
        .cloned()
        .collect();
    let mcp_stdio_exe = if resource_scope.allows_mcp("transom") {
        std::env::current_exe()
            .ok()
            .map(|path| path.display().to_string())
    } else {
        None
    };
    let images_base64 = if let Some(entry) = &reused_user_entry {
        entry_images_base64(entry)
    } else {
        std::mem::take(&mut req.images_base64)
    };
    let user_images = image_data_urls(&images_base64);
    let effort = req.effort.clone();
    let initial_leaf_id = history_branch.last().map(|entry| entry.id.clone());
    let existing_binding = load_acp_binding(ctx.ai_store.clone(), conversation_id.clone()).await;
    let resume = existing_binding.and_then(|binding| {
        (binding.agent_id == agent.id && !binding.external_session_id.trim().is_empty()).then_some(
            AcpSessionResume {
                external_session_id: binding.external_session_id,
                cwd: binding.cwd,
            },
        )
    });
    let agent_id = agent.id.clone();
    let context_window = agent.context_window.max(1);
    let budget_tracker = transom_ai::ContextBudgetTracker::new_acp(transom_ai::AcpContextSeed {
        prompt: &effective_prompt,
        image_count: images_base64.len(),
        context_window,
    });
    let input = AcpRunInput {
        agent,
        prompt: effective_prompt,
        model: (!effective_model.is_empty()).then_some(effective_model.clone()),
        effort,
        images_base64,
        cwd: None,
        resume,
        session_capture: None,
        mcp_stdio_exe,
        extra_mcp_servers,
        events: event_tx,
        execution_mode,
        protection: tool_ctx.protection(),
        plan_mode: req.plan_mode,
        exec_policy_rules: settings.exec_policy_rules.clone(),
        approval_scope,
        approval_grants: state.ai.approval_grants.clone(),
        cancel: cancel.clone(),
    };
    let acp_connection = state.ai.acp_connection(&conversation_id).await;
    let pump_ctx = PumpContext {
        run_id: req.run_id,
        conversation_id,
        host_label,
        model_name,
        recorder,
        event_tx: ctx.event_tx.clone(),
        run_resources: state.ai.run_resources.clone(),
        goals: ctx.goals.clone(),
        goal_id,
        resource_guard,
        title,
        budget_tracker,
        current_turn_entry_id,
        acp_binding: Some(AcpBindingUpdate {
            agent_id,
            model_id: effective_model,
        }),
        cancel,
        state_machine: AiRunStateMachine::new(AiRunState::Accepted),
    };
    let plan = RunPlan::acp(
        input,
        acp_connection,
        prompt_for_record,
        initial_leaf_id,
        event_rx,
        pump_ctx,
    )
    .with_reused_user_entry(reused_user_entry)
    .with_user_images(user_images);
    state.ai.run_set.spawn(execute_and_pump(plan));
}

/// 读取指定对话持久保存的 ACP 会话绑定；读取失败记录告警并按新会话处理。
async fn load_acp_binding(
    store: Arc<AiStore>,
    conversation_id: String,
) -> Option<AcpSessionBinding> {
    match tokio::task::spawn_blocking(move || store.acp_binding(&conversation_id)).await {
        Ok(Ok(binding)) => binding,
        Ok(Err(error)) => {
            log::warn!("读取对话 ACP 会话绑定失败: {error}");
            None
        }
        Err(error) => {
            log::warn!("读取对话 ACP 会话绑定任务异常结束: {error}");
            None
        }
    }
}

pub(super) fn spawn_install_acp_agent(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    agent_id: String,
    name: String,
    install_command: String,
) {
    let event_tx = ctx.event_tx.clone();
    state.ai.run_set.spawn(async move {
        super::send_ai_event(
            &event_tx,
            AiAppEvent::AcpInstallStatus {
                agent_id: agent_id.clone(),
                running: true,
                ok: None,
                detail: format!("正在安装 {name}：{install_command}"),
            },
            "ACP 安装开始",
        )
        .await;

        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &install_command]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-lc", &install_command]);
            c
        };
        let result = match capture_command_output(
            &mut cmd,
            "acp_install",
            Duration::from_secs(300),
            CancellationToken::new(),
            MAX_PROCESS_CAPTURE_BYTES,
        )
        .await
        {
            Ok(output) => {
                let ok = output.status.success();
                let mut combined = format!("{}{}", output.stdout_lossy(), output.stderr_lossy());
                if output.stdout_truncated || output.stderr_truncated {
                    combined.push_str("\n[安装输出超过上限，已截断]");
                }
                let tail: String = combined
                    .lines()
                    .rev()
                    .take(4)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                let summary: String = tail.chars().take(400).collect();
                let detail = if ok {
                    format!("{name} 安装完成")
                } else if summary.is_empty() {
                    format!("{name} 安装失败（退出码 {:?}）", output.status.code())
                } else {
                    format!("{name} 安装失败：{summary}")
                };
                (ok, detail)
            }
            Err(error) => (false, format!("{name} 安装进程失败: {error}")),
        };

        super::send_ai_event(
            &event_tx,
            AiAppEvent::AcpInstallStatus {
                agent_id,
                running: false,
                ok: Some(result.0),
                detail: result.1,
            },
            "ACP 安装完成",
        )
        .await;
    });
}

pub(super) fn spawn_probe_acp_models(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    agent_id: String,
) {
    let settings = ctx.ai_config.snapshot();
    let Some(agent) = settings
        .acp_agents
        .into_iter()
        .find(|a| a.id == agent_id)
        .or_else(|| default_acp_presets().into_iter().find(|a| a.id == agent_id))
    else {
        return;
    };
    let event_tx = ctx.event_tx.clone();
    state.ai.run_set.spawn(async move {
        match probe_acp_models(&agent).await {
            Ok(res) => {
                super::send_ai_event(
                    &event_tx,
                    AiAppEvent::AcpModelsProbed {
                        agent_id,
                        current_model: res.current_model,
                        models: res.models,
                        config_options: res.config_options,
                        capabilities: res.capabilities,
                        warnings: res.warnings,
                        error: res.acp_error,
                    },
                    "ACP 模型探测完成",
                )
                .await;
            }
            Err(err) => {
                super::send_ai_event(
                    &event_tx,
                    AiAppEvent::AcpModelsProbed {
                        agent_id,
                        current_model: None,
                        models: Vec::new(),
                        config_options: Vec::new(),
                        capabilities: None,
                        warnings: Vec::new(),
                        error: Some(err.to_string()),
                    },
                    "ACP 模型探测失败",
                )
                .await;
            }
        }
    });
}
