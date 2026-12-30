//! 基于 `rig-core` + `rig-agent` 的流式 Agent 运行时与 `Gate` 审批门。
//!
//! 设计原理（Why）：
//! - 全程使用有界通道（`tokio::sync::mpsc::channel(256)`）向控制平面泵送事件，杜绝内存无限积压；
//! - 通过 `Gate` 实现 `AgentHook`：
//!   - `on_completion_call`：执行 `CancellationToken` 检查并记录模型调用开始时间；
//!   - `on_dispatch`：执行策略引擎 `evaluate_command_policy`，需要审批时挂起等待 UI `oneshot` 确认；
//!   - `on_text_delta` / `on_reasoning_delta`：记录首字时刻并流式发送增量；
//!   - `on_model_turn_finished`：计算 `tokens/s` 并发送 [`AgentEvent::TurnEnd`]，确保工具卡片与回答顺序不乱。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt as _;
use parking_lot::{Mutex, RwLock};
use rig_agent::agent::{AgentBuilder, MultiTurnStreamItem};
use rig_agent::completion::PromptError;
use rig_core::completion::{GenerationOptions, OnUnsupported};
use rig_core::driver::DynModel;
use rig_core::message::{Message, UserContent};
use rig_core::operation::Completion;
use rig_core::providers::anthropic::AnthropicConfig;
use rig_core::providers::openai::OpenAIConfig;
use rig_core::providers::openai::wire::{Dialect, OPENCODE_GO};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use transom_core::{AiApprovalDecision, AiRunStage};

use crate::compaction::{compaction_settings_for_window, entries_since_last_compaction};
use crate::hooks::{HookContext, HookEvent, HookExecutor};
use crate::runner_context::{build_run_preamble, prepare_run_context};
use crate::runner_gate::Gate;
use crate::runner_supervisor::{RunLimits, is_transient_model_error, transient_retry_delay};
use crate::tools::plan::PlanSnapshot;
use crate::tools::{ApprovalSummary, ToolExecutionCard, ToolRuntimeContext, attach_tools};
use crate::working_state::{
    CompactHistoryParams, SessionWorkingState, aggressive_compact_history,
    is_context_overflow_error,
};
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::config::{ModelTarget, ProviderProtocol};
use transom_ai_contracts::error::AiError;
use transom_ai_contracts::exec_policy::ExecPolicyRule;
use transom_ai_contracts::memory::MemorySnapshot;
use transom_ai_contracts::policy::ExecutionMode;
use transom_ai_contracts::session::SessionEntry;
use transom_ai_contracts::thinking::build_request_params;

/// 运行时向外泵送的事件通道容量（有界）。
pub const EVENT_CHANNEL_CAPACITY: usize = 256;

/// 发往控制平面 / UI 的流式运行时事件。
///
/// 所有会改变会话状态的事件共用一个有序有界通道；调用方必须等待发送完成，
/// 从而保证工具卡片、计划与轮次终态不会因多通道竞争而乱序。
pub enum AgentEvent {
    TextDelta(String),
    ReasoningDelta(String),
    /// 运行阶段变化，供界面展示真实进度。
    Stage(AiRunStage),
    TurnEnd(TurnOutput),
    ToolCard(ToolExecutionCard),
    Plan(PlanSnapshot),
    Approval(ApprovalRequest),
    TerminalHandoff(HandoffRequest),
    /// 外部 ACP 会话已建立或恢复，携带实际外部会话 ID 供控制平面立即持久化绑定。
    AcpSessionEstablished(crate::acp::AcpSessionInfo),
}

/// 一轮模型响应的规范化收尾结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnOutput {
    pub reasoning: String,
    pub text: String,
    pub tokens_per_sec: Option<f32>,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub model_duration_ms: u64,
    pub ttft_ms: Option<u64>,
    /// 供应商是否同时上报了本轮输入与输出 Token（用于上下文统计校准）。
    pub usage_reported: bool,
}

/// 待用户确认的审批请求。
pub struct ApprovalRequest {
    pub summary: ApprovalSummary,
    pub suggested_prefix: Option<String>,
    pub impact_note: Option<String>,
    pub respond: oneshot::Sender<AiApprovalDecision>,
}

/// 请求将高危/交互式命令移交至终端由用户手动执行的挂起通道。
pub struct HandoffRequest {
    pub host_label: String,
    pub command: String,
    pub respond: oneshot::Sender<Result<Option<String>, ()>>,
}

/// 发起一次 Agent 运行的完整输入。
pub struct RunInput {
    pub target: ModelTarget,
    /// 用于服务端会话路由与提示缓存复用的稳定键。
    pub session_cache_key: String,
    pub prompt: String,
    pub images_base64: Vec<(String, String)>,
    pub history_branch: Vec<SessionEntry>,
    /// 上下文压缩或工作状态准备后注入系统提示词的工作状态 Markdown。
    pub working_state_md: Option<String>,
    /// 运行级超时与瞬时错误重试上限。
    pub limits: RunLimits,
    pub memory: MemorySnapshot,
    pub active_skill_prompt: Option<String>,
    pub available_skills: Vec<crate::skills::SkillSummary>,
    pub response_language: Option<String>,
    pub execution_mode: Arc<RwLock<ExecutionMode>>,
    pub plan_mode: bool,
    pub exec_policy_rules: Vec<ExecPolicyRule>,
    pub approval_scope: ApprovalScope,
    pub approval_grants: Arc<RwLock<ApprovalGrantStore>>,
    pub hook_executor: Option<Arc<dyn HookExecutor>>,
    pub max_turns: usize,
    pub tool_ctx: ToolRuntimeContext,
    pub events: mpsc::Sender<AgentEvent>,
    pub cancel: CancellationToken,
    pub steer_queue: Arc<Mutex<VecDeque<String>>>,
}

/// 判断目标地址是否属于 OpenCode Go 网关。
fn is_opencode_go_base_url(base_url: &str) -> bool {
    let base = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    base.starts_with("https://opencode.ai/zen/go")
        || base.starts_with("https://opencode.ai/inference/go")
}

/// 构造匹配当前 OpenCode Go 基础地址的方言。
///
/// OpenCode Go 在不同基础地址下使用不同的路径布局：统一的
/// `inference/go` 根地址需要 `/openai/v1/...`，而已经包含 `/v1` 的兼容地址
/// 只需要 `/responses` 或 `/chat/completions`。方言还必须保留 Go 的
/// `x-opencode-session` 请求头，否则服务端会在进入模型前返回 400。
fn opencode_go_dialect(base_url: &str) -> Dialect {
    let mut dialect = OPENCODE_GO;
    let base = base_url.trim().trim_end_matches('/').to_ascii_lowercase();
    if base.ends_with("/v1") {
        dialect.quirks.completion_path = "/chat/completions";
        dialect.quirks.responses.path = "/responses";
    } else if base.ends_with("/zen/go") {
        dialect.quirks.completion_path = "/v1/chat/completions";
        dialect.quirks.responses.path = "/v1/responses";
    }
    dialect
}

/// 构造 OpenAI 形状客户端，并对已知 OpenCode Go 地址启用会话路由方言。
fn openai_config(target: &ModelTarget) -> OpenAIConfig {
    let mut cfg = if is_opencode_go_base_url(&target.base_url) {
        OpenAIConfig::with_key(
            &opencode_go_dialect(&target.base_url),
            target.api_key.clone(),
        )
    } else {
        OpenAIConfig::new(target.api_key.clone())
    };
    if !target.base_url.trim().is_empty() {
        cfg.base_url = target.base_url.trim_end_matches('/').to_owned();
    }
    cfg
}

/// 构造单次运行的通用生成选项；OpenCode Go 使用会话键稳定路由与提示缓存。
///
/// `rig-core` 对 `opencode-go` 方言（chat 与 responses）均未内置 `parallel_tool_calls` 映射，
/// 继续设置只会触发无害但高频的跳过告警且不会进入请求体，因此在此显式跳过。
fn generation_options(base_url: &str, session_cache_key: &str) -> GenerationOptions {
    let mut options = GenerationOptions::new();
    let cache_key = session_cache_key.trim();
    if is_opencode_go_base_url(base_url) {
        if !cache_key.is_empty() {
            options = options.cache_key(cache_key);
        }
    } else {
        options = options.parallel_tool_calls(true);
    }
    options
}

/// 根据 [`ModelTarget`] 构造供应商无关的 [`DynModel<Completion>`]。
pub fn build_dyn_model(target: &ModelTarget) -> DynModel<Completion> {
    match target.protocol {
        ProviderProtocol::OpenAi => {
            let cfg = openai_config(target);
            cfg.client().chat(target.model.clone()).erase()
        }
        ProviderProtocol::OpenAiResponses => {
            let cfg = openai_config(target);
            cfg.client().responses(target.model.clone()).erase()
        }
        ProviderProtocol::Anthropic => {
            let mut cfg = AnthropicConfig::new(target.api_key.clone());
            if !target.base_url.trim().is_empty() {
                cfg.base_url = target.base_url.trim_end_matches('/').to_owned();
            }
            cfg.client().completion(target.model.clone()).erase()
        }
    }
}

/// 启动一次多轮流式 Agent 运行（可注入自定义/Mock [`DynModel`] 供单测使用）。
///
/// 自行完成上下文准备（含自动压缩）后执行；控制平面预持久化压缩检查点时使用
/// [`run_prepared_with_model`] 避免重复准备。
pub async fn run_with_model(
    model: DynModel<Completion>,
    mut input: RunInput,
) -> Result<(), AiError> {
    prepare_run_context(&mut input).await?;
    run_prepared_with_model(model, input).await
}

/// 使用已经完成 [`prepare_run_context`] 的输入运行一次 Agent（不做额外压缩准备）。
pub async fn run_prepared_with_model(
    model: DynModel<Completion>,
    input: RunInput,
) -> Result<(), AiError> {
    let initial_ws = input.working_state_md.clone();
    run_attempt(
        model,
        &input,
        input.history_branch.as_slice(),
        initial_ws.as_deref(),
    )
    .await
    .map_err(|(err, _)| err)
}

/// 支持 413 / 上下文超限自动激进压缩并重试 1 次的 Agent 运行入口。
pub async fn run_with_model_factory(
    factory: impl Fn() -> DynModel<Completion>,
    mut input: RunInput,
) -> Result<(), AiError> {
    prepare_run_context(&mut input).await?;
    run_prepared_with_model_factory(factory, input).await
}

/// 使用已经完成 [`prepare_run_context`] 的输入运行，并支持 413 激进压缩重试。
///
/// 仅当首次尝试尚未向 UI 发出任何可见流式输出或工具卡片时才静默重试，
/// 避免已产生半截输出时重跑导致界面内容撕裂。
pub async fn run_prepared_with_model_factory(
    factory: impl Fn() -> DynModel<Completion>,
    input: RunInput,
) -> Result<(), AiError> {
    let initial_ws = input.working_state_md.clone();
    match run_initial_attempt_with_retry(
        &factory,
        &input,
        input.history_branch.as_slice(),
        initial_ws.as_deref(),
    )
    .await
    {
        Ok(()) => Ok(()),
        Err((AiError::ModelCallFailed { ref reason, .. }, false))
            if is_context_overflow_error(reason) =>
        {
            log::warn!(
                "检测到首轮模型请求上下文超限或 413 响应（尚未产出可见输出），正在执行激进压缩并重注入工作状态重试: {reason}"
            );
            let settings = compaction_settings_for_window(input.target.context_window);
            let working_state =
                SessionWorkingState::from_history(&input.history_branch, &input.prompt);
            let ws_md = input
                .working_state_md
                .clone()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| working_state.render_markdown());
            let compact_history = aggressive_compact_history(
                &input.history_branch,
                CompactHistoryParams {
                    state: &working_state,
                    keep_recent_tokens: settings.keep_recent_tokens,
                    max_tool_chars: 300,
                    overflowed: true,
                },
            )
            .unwrap_or_else(|| input.history_branch.clone());
            run_attempt(factory(), &input, &compact_history, Some(&ws_md))
                .await
                .map_err(|(err, _)| err)
        }
        Err((
            AiError::ModelCallFailed {
                protocol,
                model,
                reason,
            },
            true,
        )) if is_context_overflow_error(&reason) => Err(AiError::ModelCallFailed {
            protocol,
            model,
            reason: format!(
                "{reason}（本轮已产出部分输出，为避免内容撕裂未自动重跑，请执行 /compact 压缩上下文后继续）"
            ),
        }),
        Err((err, _)) => Err(err),
    }
}

/// 在尚未产生可见输出时对瞬时模型错误执行有界退避重试。
async fn run_initial_attempt_with_retry<F>(
    factory: &F,
    input: &RunInput,
    history_branch: &[SessionEntry],
    working_state_md: Option<&str>,
) -> Result<(), (AiError, bool)>
where
    F: Fn() -> DynModel<Completion>,
{
    let mut attempt = 0usize;
    loop {
        let result = run_attempt(factory(), input, history_branch, working_state_md).await;
        let Err((error, emitted)) = result else {
            return result;
        };
        if emitted
            || attempt >= input.limits.max_transient_retries
            || !is_transient_model_error(&error)
            || input.cancel.is_cancelled()
        {
            return Err((error, emitted));
        }
        attempt = attempt.saturating_add(1);
        let delay = transient_retry_delay(attempt);
        log::warn!(
            "模型调用遇到可重试瞬时错误，{} 秒后执行第 {} 次重试: {error}",
            delay.as_secs(),
            attempt
        );
        tokio::select! {
            _ = input.cancel.cancelled() => return Err((AiError::Cancelled, emitted)),
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

async fn run_attempt(
    model: DynModel<Completion>,
    input: &RunInput,
    history_branch: &[SessionEntry],
    working_state_md: Option<&str>,
) -> Result<(), (AiError, bool)> {
    let preamble = build_run_preamble(input, working_state_md);

    let max_turns = input.max_turns.max(1);
    let tool_ctx = input.tool_ctx.clone();
    let mut builder = AgentBuilder::new(model)
        .preamble(&preamble)
        .default_max_turns(max_turns)
        // 允许并行工具调用；OpenCode Go 同时携带稳定的会话缓存键。
        .options(generation_options(
            &input.target.base_url,
            &input.session_cache_key,
        ))
        .on_unsupported(OnUnsupported::Ignore);
    builder = attach_tools(builder, &tool_ctx);

    if let Some(max_tokens) = input.target.request_max_tokens() {
        builder = builder.max_tokens(max_tokens);
    }
    if let Some(params) = build_request_params(
        input.target.protocol,
        input.target.thinking_switch,
        input.target.effort,
        true,
    ) {
        builder = builder.additional_params(params);
    }

    let last_summary = Arc::new(Mutex::new(String::new()));
    let visible_output_emitted = Arc::new(AtomicBool::new(false));
    let gate = Gate {
        events: input.events.clone(),
        tool_ctx: input.tool_ctx.clone(),
        execution_mode: input.execution_mode.clone(),
        plan_mode: input.plan_mode,
        exec_policy_rules: input.exec_policy_rules.clone(),
        approval_scope: input.approval_scope.clone(),
        approval_grants: input.approval_grants.clone(),
        hook_executor: input.hook_executor.clone(),
        cancel: input.cancel.clone(),
        steer_queue: input.steer_queue.clone(),
        call_started: Mutex::new(None),
        first_delta: Mutex::new(None),
        first_delta_seen: AtomicBool::new(false),
        last_delta_stage: std::sync::atomic::AtomicU8::new(0),
        visible_output_emitted: visible_output_emitted.clone(),
        last_summary: last_summary.clone(),
        pending_tool_hooks: Mutex::new(std::collections::HashMap::new()),
    };

    let agent = builder.add_hook(gate).build();
    let history = to_rig_history(history_branch);
    let user_msg = build_user_message(&input.prompt, &input.images_base64, input.target.vision);

    let mut stream = agent.prompt(user_msg).history(history).stream();
    let mut run_result = Ok(());
    let idle_timeout = input.limits.model_idle_timeout;
    loop {
        let next = tokio::select! {
            biased;
            _ = input.cancel.cancelled() => {
                run_result = Err(AiError::Cancelled);
                break;
            }
            item = tokio::time::timeout(idle_timeout, stream.next()) => match item {
                Ok(item) => item,
                Err(_) => {
                    run_result = Err(AiError::Timeout {
                        operation: format!("模型响应（{}）", input.target.model),
                        timeout_secs: idle_timeout.as_secs(),
                    });
                    break;
                }
            },
        };
        let Some(item) = next else {
            break;
        };
        match item {
            Ok(MultiTurnStreamItem::FinalResponse(_)) => break,
            Ok(_) => {}
            Err(err) => {
                if input.cancel.is_cancelled() {
                    run_result = Err(AiError::Cancelled);
                } else {
                    run_result = Err(classify_stream_error(
                        input.target.protocol.as_str(),
                        &input.target.model,
                        err,
                    ));
                }
                break;
            }
        }
    }

    if let Some(exec) = &input.hook_executor
        && !input.cancel.is_cancelled()
    {
        let summary = last_summary.lock().clone();
        let default_target = &input.tool_ctx.default_target;
        let target_id = default_target.host_id.clone().or_else(|| {
            default_target
                .label
                .eq_ignore_ascii_case("本机 (Local)")
                .then(|| "local".to_owned())
        });
        let hook_ctx = HookContext {
            tool_name: None,
            args_json: None,
            command: None,
            target_label: input.tool_ctx.host_label(),
            target_id,
            tool_ok: Some(run_result.is_ok()),
            summary,
        };
        let outcome = exec.execute(HookEvent::Stop, &hook_ctx).await;
        if let Some(reason) = outcome.blocked_reason {
            log::warn!("AI 停止 Hook 返回失败信息: {reason}");
        }
    }

    let emitted = visible_output_emitted.load(Ordering::Acquire);
    run_result.map_err(|err| (err, emitted))
}

fn classify_stream_error(protocol: &str, model: &str, error: PromptError) -> AiError {
    match error {
        PromptError::MaxTurns { max_turns, .. } => AiError::MaxTurnsExceeded { max_turns },
        PromptError::Cancelled { .. } => AiError::Cancelled,
        other => AiError::ModelCallFailed {
            protocol: protocol.to_owned(),
            model: model.to_owned(),
            reason: other.to_string(),
        },
    }
}

/// 生产环境标准入口：根据 [`ModelTarget`] 构造真实客户端并执行（支持 413 自动降级重试）。
pub async fn run(input: RunInput) -> Result<(), AiError> {
    let target = input.target.clone();
    run_with_model_factory(move || build_dyn_model(&target), input).await
}

/// 控制平面预准备并持久化压缩检查点后的标准入口。
pub async fn run_prepared(input: RunInput) -> Result<(), AiError> {
    let target = input.target.clone();
    run_prepared_with_model_factory(move || build_dyn_model(&target), input).await
}

fn to_rig_history(entries: &[SessionEntry]) -> Vec<Message> {
    let refs: Vec<&SessionEntry> = entries.iter().collect();
    let effective = entries_since_last_compaction(&refs);
    let projected = crate::context_ledger::project_entries(effective);
    let messages = crate::context_ledger::flatten_messages(&projected);
    crate::context_ledger::merge_adjacent_messages(messages)
}

fn build_user_message(prompt: &str, images_base64: &[(String, String)], vision: bool) -> Message {
    if !vision || images_base64.is_empty() {
        return Message::user(prompt.to_owned());
    }
    let mut contents = Vec::with_capacity(images_base64.len() + 1);
    contents.push(UserContent::text(prompt.to_owned()));
    for (media_type, b64) in images_base64 {
        let media = match media_type.as_str() {
            "image/jpeg" => Some(rig_core::message::ImageMediaType::JPEG),
            "image/webp" => Some(rig_core::message::ImageMediaType::WEBP),
            "image/gif" => Some(rig_core::message::ImageMediaType::GIF),
            _ => Some(rig_core::message::ImageMediaType::PNG),
        };
        contents.push(UserContent::image_base64(b64.clone(), media, None));
    }
    Message::User { content: contents }
}

#[cfg(test)]
mod tests {
    use super::{classify_stream_error, generation_options, opencode_go_dialect};
    use rig_agent::completion::PromptError;
    use rig_core::completion::{CompletionRequest, GenerationOptions};
    use rig_core::message::Message;
    use rig_core::providers::openai::OpenAIConfig;
    use rig_core::wire::{Mode, Wire as _};
    use transom_ai_contracts::AiError;

    #[test]
    fn maps_max_turns_to_recoverable_domain_error() {
        let error = PromptError::MaxTurns {
            max_turns: 100,
            chat_history: Vec::new(),
            prompt: Message::user("继续"),
        };
        assert!(matches!(
            classify_stream_error("openai", "test-model", error),
            AiError::MaxTurnsExceeded { max_turns: 100 }
        ));
    }

    #[test]
    fn opencode_go_generation_options_use_stable_cache_key() {
        let options = generation_options("https://opencode.ai/zen/go/v1", "conversation-1");
        assert_eq!(options.cache_key.as_deref(), Some("conversation-1"));
        assert_eq!(options.parallel_tool_calls, None);

        let options = generation_options("https://opencode.ai/inference/go", "conversation-2");
        assert_eq!(options.cache_key.as_deref(), Some("conversation-2"));
        assert_eq!(options.parallel_tool_calls, None);

        let other = generation_options("https://api.openai.com/v1", "conversation-1");
        assert_eq!(other.cache_key, None);
        assert_eq!(other.parallel_tool_calls, Some(true));
    }

    #[test]
    fn opencode_go_dialect_matches_base_url_layout() {
        assert_eq!(
            opencode_go_dialect("https://opencode.ai/zen/go/v1")
                .quirks
                .responses
                .path,
            "/responses"
        );
        assert_eq!(
            opencode_go_dialect("https://opencode.ai/inference/go")
                .quirks
                .responses
                .path,
            "/openai/v1/responses"
        );
    }

    #[test]
    fn opencode_go_responses_request_carries_session_header() {
        let base_url = "https://opencode.ai/zen/go/v1";
        let config = OpenAIConfig::with_key(&opencode_go_dialect(base_url), "test-key")
            .with_base_url(base_url);
        let model = config.client().responses("deepseek-v4.1-flash");
        let request = CompletionRequest::new("hi")
            .options(GenerationOptions::new().cache_key("conversation-1"));
        let encoded = model
            .wire
            .encode(request, Mode::Streaming)
            .expect("OpenCode Go Responses 请求应编码成功");

        assert_eq!(
            encoded.request.uri(),
            "https://opencode.ai/zen/go/v1/responses"
        );
        assert_eq!(
            encoded
                .request
                .headers()
                .get("x-opencode-session")
                .and_then(|value| value.to_str().ok()),
            Some("conversation-1")
        );
    }

    #[test]
    fn opencode_go_responses_wire_body_reflects_actual_runner_options() {
        use rig_core::completion::OnUnsupported;
        use rig_core::wire::Body;
        use transom_ai_contracts::config::ProviderProtocol;
        use transom_ai_contracts::thinking::{ThinkingEffort, ThinkingSwitch, build_request_params};

        let base_url = "https://opencode.ai/zen/go/v1";
        let config = OpenAIConfig::with_key(&opencode_go_dialect(base_url), "test-key")
            .with_base_url(base_url);
        let model = config.client().responses("deepseek-v4.1-flash");

        let mut request = CompletionRequest::new("hi")
            .options(generation_options(base_url, "conversation-1"))
            .on_unsupported(OnUnsupported::Ignore);
        request.additional_params = build_request_params(
            ProviderProtocol::OpenAiResponses,
            ThinkingSwitch::None,
            Some(ThinkingEffort::Medium),
            true,
        );

        let encoded = model
            .wire
            .encode(request, Mode::Streaming)
            .expect("OpenCode Go Responses 请求应编码成功");
        let Body::Bytes(bytes) = encoded.request.body() else {
            panic!("预期 JSON Bytes 请求体");
        };
        let body: serde_json::Value =
            serde_json::from_slice(bytes).expect("请求体应为合法 JSON");

        // 实证核对：rig-core 跳过 parallel_tool_calls，且 cache_key 仅进请求头不进 body。
        assert!(body.get("parallel_tool_calls").is_none(), "body: {body}");
        assert!(body.get("prompt_cache_key").is_none(), "body: {body}");
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning"]["effort"], "medium");
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert_eq!(
            encoded
                .request
                .headers()
                .get("x-opencode-session")
                .and_then(|value| value.to_str().ok()),
            Some("conversation-1")
        );
    }

    #[test]
    fn opencode_go_chat_wire_body_reflects_actual_runner_options() {
        use rig_core::completion::OnUnsupported;
        use rig_core::wire::Body;

        let base_url = "https://opencode.ai/zen/go/v1";
        let config = OpenAIConfig::with_key(&opencode_go_dialect(base_url), "test-key")
            .with_base_url(base_url);
        let model = config.client().chat("deepseek-v4.1-flash");
        let request = CompletionRequest::new("hi")
            .options(generation_options(base_url, "conversation-1"))
            .on_unsupported(OnUnsupported::Ignore);

        let encoded = model
            .wire
            .encode(request, Mode::Streaming)
            .expect("OpenCode Go Chat 请求应编码成功");
        let Body::Bytes(bytes) = encoded.request.body() else {
            panic!("预期 JSON Bytes 请求体");
        };
        let body: serde_json::Value =
            serde_json::from_slice(bytes).expect("请求体应为合法 JSON");

        assert!(body.get("parallel_tool_calls").is_none(), "body: {body}");
        assert!(body.get("prompt_cache_key").is_none(), "body: {body}");
        assert_eq!(
            encoded
                .request
                .headers()
                .get("x-opencode-session")
                .and_then(|value| value.to_str().ok()),
            Some("conversation-1")
        );
    }
}
