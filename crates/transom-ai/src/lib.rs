//! Transom 智能运维助手运行时：rig Agent 编排、协议适配、工具执行与安全审批。
//!
//! 配置、会话、策略、审计、检查点与记忆等稳定契约由 `transom-ai-contracts` 提供；
//! 本 crate 通过兼容重导出保持既有调用面，同时让存储层无需依赖完整运行时。

pub mod acp;
pub(crate) mod acp_handlers;
pub mod acp_parse;
pub mod acp_probe;
pub(crate) mod approval_flow;
pub mod bm25;
pub mod compaction;
pub mod context_budget;
mod context_ledger;
pub mod discovery;
pub mod hooks;
pub mod mcp_server;
pub(crate) mod mcp_tools;
pub mod output_store;
mod process_cleanup;
mod protocol_lines;
pub mod redact;
pub mod runner;
pub(crate) mod runner_context;
pub(crate) mod runner_gate;
pub(crate) mod runner_gate_policy;
pub mod runner_single;
pub(crate) mod runner_supervisor;
mod stage;
pub mod tools;
pub mod working_state;

pub use transom_ai_contracts::AiMcpServerConfig;
pub use transom_ai_contracts::policy::{
    EffectPolicyOutcome, EffectPolicyRequest, evaluate_effect_policy,
};
pub use transom_ai_contracts::{
    approval, audit, checkpoint, choices, config, error, exec_policy, journal, memory, policy,
    session, skills, thinking,
};

pub use acp::{
    AcpConnection, AcpRunInput, AcpSessionInfo, AcpSessionResume, is_acp_command_available,
    run_acp_turn, run_acp_turn_on_connection,
};
pub use acp_probe::{AcpModelProbeResult, AcpModelProbeSource, probe_acp_models};
pub use approval::{ApprovalGrantStore, ApprovalScope};
pub use audit::AiAuditEntry;
pub use bm25::{Bm25Document, Bm25Hit, Bm25Index};
pub use checkpoint::{CheckpointManifest, FileBackupRecord, TurnCheckpoint};
pub use choices::{ExtractedChoices, extract_prompt_choices};
pub use compaction::{
    PreambleExtra, SessionPromptContext, build_compaction_transcript,
    build_compaction_working_state_hint, build_system_preamble, build_system_preamble_with_extra,
    split_previous_compaction, strip_ansi, truncate_tool_output,
};
pub use config::{
    AcpAgentConfig, AiSettings, DEFAULT_COMMAND_TIMEOUT_SECS, DEFAULT_MAX_TOKENS,
    DEFAULT_MAX_TURNS, ModelConfig, ModelTarget, PRESETS, ProviderConfig, ProviderPreset,
    ProviderProtocol, RunningMessageBehavior, default_acp_presets, language_instruction,
    new_provider_id, provider_from_preset, provider_model_id,
};
pub use context_budget::{
    AcpContextSeed, ContextBudgetTracker, ContextTurnUsage, IMAGE_TOKEN_ESTIMATE, RigContextSeed,
    build_local_compaction_summary, context_breakdown_after_compaction,
    context_breakdown_after_compaction_with_retained, latest_context_breakdown,
};
pub use discovery::{
    ConnectionTestResult, DiscoveredModel, discover_models, infer_context_window,
    parse_models_payload, test_provider_connection,
};
pub use error::{AiError, ToolError};
pub use exec_policy::{
    ChainEvalResult, ExecPolicyAction, ExecPolicyRule, evaluate_command_chain,
    explain_command_impact, extract_command_prefix, split_shell_segments,
};
pub use hooks::{
    HookAction, HookContext, HookEvent, HookExecutor, HookMatcher, HookOutcome, HookRule,
    rule_matches, send_webhook_json,
};
pub use journal::{RunJournalCheckpoint, RunJournalEventKind};
pub use mcp_server::{
    MCP_PROTOCOL_VERSION, McpServer, McpServerBackend, McpSessionInfo, serve_local_socket,
    serve_stream,
};
pub use memory::{
    MemoryProposal, MemorySnapshot, append_host_fact, read_memory_file_limited,
    resolve_sandbox_path,
};
pub use output_store::{
    OutputArtifactBackend, StoredOutputArtifact, ToolOutputStore, ToolOutputStorePool,
};
pub use policy::{
    BlockingCommandHit, CommandPolicyContext, ExecutionMode, HostProtection, MAX_BULK_TARGETS,
    PolicyDecision, ShellCommandAssessment, ToolRisk, assess_shell_command, classify_shell_command,
    detect_blocking_command, evaluate_bulk_policy, evaluate_command_policy, evaluate_policy,
    format_blocking_command_hint,
};
pub use redact::redact_secrets_for_model;
pub use runner::{
    AgentEvent, ApprovalRequest, EVENT_CHANNEL_CAPACITY, HandoffRequest, RunInput, TurnOutput, run,
    run_prepared, run_prepared_with_model, run_prepared_with_model_factory, run_with_model,
    run_with_model_factory,
};
pub use runner_context::{
    PreparedRunContext, build_run_preamble, context_budget_for_run, measure_preamble_breakdown,
    prepare_run_context,
};
pub use runner_single::{
    generate_inline_command, generate_inline_command_with_cancel, summarize_for_compaction,
    summarize_for_compaction_with_cancel,
};
pub use runner_supervisor::RunLimits;
pub use session::{
    ChatRole, ConversationSummary, SessionEntry, SessionEntryKind, SessionScope, SessionTree,
    TurnUsageRecord, extract_host_mentions,
};
pub use skills::{
    SkillDefinition, SkillSummary, builtin_skills, delete_custom_skill, extract_skill_command,
    import_skill_from_path, load_all_skills, load_skills_with_disabled, match_skill,
    parse_skill_markdown, read_skill_resource, save_custom_skill, summarize_enabled_skills,
};
pub use thinking::{
    ThinkingEffort, ThinkingSwitch, build_request_params, fallback_effort, request_params,
};
pub use tools::{
    AiMemorySkillsAction, ApiClientAction, AppActionBridge, AppBridgeDomain, AppSettingsOpsAction,
    AppToolVisibility, ApprovalSummary, BulkHostTarget, ContainerWorkspaceAction, DelegateMode,
    DelegateTaskRequest, ExecCommandResult, ForwardExecutor, GitWorkspaceAction, HostMonitorAction,
    KnowledgeSearcher, LockedSession, MemoryWriter, PortForwardKind, PortForwardOpsAction,
    RemoteExecutor, RemoteFsExecutor, ResolvedToolTarget, RuntimeInspector, SessionCatalogAction,
    SftpTransferAction, SkillLoader, SnapshotBlobStore, SubagentModelTier, SubagentRunner,
    TerminalContextProvider, ToolCapabilities, ToolExecutionCard, ToolIoContext,
    ToolRuntimeContext, ToolTargetResolver, TransferDirection, WorkspaceControlAction,
    assess_tool_call, estimate_tool_schema_tokens, parse_app_action,
    plan::{PlanSnapshot, PlanStep, PlanStepStatus},
    resolve_bulk_targets, target_argument_for_tool, with_io_guard,
};
pub use transom_ai_contracts::AcpSessionBinding;
pub use transom_ai_contracts::ids::{ApprovalRequestId, ConversationId, RunId, ToolCallId};
pub use working_state::{
    CompactHistoryParams, SessionWorkingState, aggressive_compact_history,
    is_context_overflow_error,
};

/// 进程级共享 `reqwest::Client` 连接池单例（供模型发现与 Webhook 共用）。
pub(crate) fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> =
        std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|err| format!("构建共享 HTTP 客户端失败: {err}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}
