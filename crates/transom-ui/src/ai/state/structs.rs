//! AI 面板状态组合根下的各领域状态结构体与默认值。

use std::collections::{HashMap, HashSet};

use super::super::attachments::ComposerAttachment;
use super::super::mention_menu::AiMentionCandidate;
use super::super::metrics_model::AiSessionMetrics;
use super::super::state_types::{ActiveAiRun, ActiveAiSessionInfo, AiTargetMode};
use transom_ai_contracts::{
    AiSettings, ConversationSummary, ConversationViewState, ExecutionMode, ProviderProtocol,
    ThinkingEffort,
};
use transom_core::{
    AiApprovalDto, AiApprovalGrantDto, AiConversationResourceScope, AiGoal, AiPlanDto,
    AiResourceDiagnostic, SessionId, TabId,
};

/// 设置、模型选择与 ACP 探测状态。
#[derive(Default)]
pub(crate) struct AiConfigUiState {
    pub(crate) settings: AiSettings,
    pub(crate) selected_model_id: String,
    pub(crate) selected_effort: Option<ThinkingEffort>,
    pub(crate) execution_mode: ExecutionMode,
    pub(crate) selected_protocol: ProviderProtocol,
    pub(crate) active_acp_agent_id: Option<String>,
    pub(crate) discovery_status: Option<String>,
    pub(crate) discovered_models: Vec<(String, Option<u32>)>,
    pub(crate) acp_install_status: Option<(String, bool, String)>,
    pub(crate) pending_settings_load: Option<String>,
    pub(crate) pending_settings_save: Option<String>,
}

/// 会话选择、消息流与统计状态。
pub(crate) struct AiConversationUiState {
    /// 外壳注入的当前活动标签页会话快照（不代表最终锁定目标）。
    pub(crate) workspace_active_session: Option<ActiveAiSessionInfo>,
    /// 当前生效的主目标会话（由 `target_mode` 与可用会话共同解析）。
    pub(crate) active_session: Option<ActiveAiSessionInfo>,
    /// 目标会话选择模式（跟随标签页 / 仅全局 / 手动锁定）。
    pub(crate) target_mode: AiTargetMode,
    /// 等待连接完成后自动锁定的目标会话 ID。
    pub(crate) pending_pin_session_id: Option<SessionId>,
    pub(crate) connected_sessions: Vec<ActiveAiSessionInfo>,
    pub(crate) extra_scope_tabs: HashSet<TabId>,
    /// 未打开终端标签页、但被勾选加入后台静默协同的已保存 SSH 会话 ID。
    pub(crate) extra_scope_sessions: HashSet<SessionId>,
    pub(crate) conversations: Vec<ConversationSummary>,
    pub(crate) show_archived_history: bool,
    pub(crate) active_conversation_id: Option<String>,
    pub(crate) active_conversation_title: Option<String>,
    pub(crate) metrics: AiSessionMetrics,
    /// 会话切换序号，用于丢弃后台读取迟到的旧会话。
    pub(crate) load_seq: u64,
    /// 记忆刷新序号，用于丢弃活动主机切换前发起的旧读取。
    pub(crate) memory_load_seq: u64,
    /// 各对话的阅读位置与卡片展开状态内存缓存（由 SQLite 持久化层跨启动恢复）。
    pub(crate) view_states: HashMap<String, ConversationViewState>,
    /// 各对话的长期目标快照（按对话 ID 索引，独立于聊天消息流）。
    pub(crate) goals: HashMap<String, AiGoal>,
    /// 当前对话的活动分支叶节点 ID。
    pub(crate) active_leaf_id: Option<String>,
    /// 当前对话可切换的分支列表。
    pub(crate) branches: Vec<super::super::state_types::ConversationBranchInfo>,
    /// 当前分支是否还有更早的历史页可加载。
    pub(crate) history_has_more: bool,
    /// 已从叶节点向根方向加载的条目数（用于下一页偏移）。
    pub(crate) history_loaded_entries: usize,
    /// 会话内搜索面板是否展开。
    pub(crate) search_open: bool,
    /// 会话内搜索是否包含工具输出。
    pub(crate) search_include_tools: bool,
    /// 最近一次会话内搜索结果。
    pub(crate) search_results: Vec<transom_ai_contracts::SessionSearchHit>,
    /// 当前会话资源允许范围（技能/工具/MCP/扩展能力强类型白名单）。
    pub(crate) resource_scope: AiConversationResourceScope,
    /// 统一资源诊断列表。
    pub(crate) resource_diagnostics: Vec<AiResourceDiagnostic>,
    /// 当前会话可见审批授权缓存。
    pub(crate) approval_grants: Vec<AiApprovalGrantDto>,
    /// 资源详情读取内容。
    pub(crate) resource_detail: Option<String>,
}

impl Default for AiConversationUiState {
    fn default() -> Self {
        Self {
            workspace_active_session: None,
            active_session: None,
            target_mode: AiTargetMode::FollowActiveTab,
            pending_pin_session_id: None,
            connected_sessions: Vec::new(),
            extra_scope_tabs: HashSet::new(),
            extra_scope_sessions: HashSet::new(),
            conversations: Vec::new(),
            show_archived_history: false,
            active_conversation_id: None,
            active_conversation_title: None,
            metrics: AiSessionMetrics::default(),
            load_seq: 0,
            memory_load_seq: 0,
            view_states: HashMap::new(),
            goals: HashMap::new(),
            active_leaf_id: None,
            branches: Vec::new(),
            history_has_more: false,
            history_loaded_entries: 0,
            search_open: false,
            search_include_tools: false,
            search_results: Vec::new(),
            resource_scope: AiConversationResourceScope::default(),
            resource_diagnostics: Vec::new(),
            approval_grants: Vec::new(),
            resource_detail: None,
        }
    }
}

/// 当前运行、审批、计划、任务与消息队列状态。
pub(crate) struct AiRunUiState {
    pub(crate) active_runs: Vec<ActiveAiRun>,
    /// 后台运行中对话的消息流数据模型（Key 为 `run_id`）。
    pub(crate) background_streams: HashMap<String, super::stream::MessageStreamModel>,
    pub(crate) pending_approvals: Vec<AiApprovalDto>,
    pub(crate) background_run_errors: HashMap<String, String>,
    pub(crate) background_run_paused: HashSet<String>,
    pub(crate) background_run_cancelled: HashSet<String>,
    pub(crate) active_plan: Option<AiPlanDto>,
    pub(crate) active_stage: Option<transom_core::AiRunStage>,
    pub(crate) handoff_pending: Option<(String, String, String)>,
    pub(crate) queued_messages: Vec<super::super::queue::QueuedPrompt>,
    pub(crate) queue_expanded: bool,
    pub(crate) queue_paused_by_cancel: bool,
    pub(crate) pending_interrupt_send: Option<super::super::queue::QueuedPrompt>,
    pub(crate) managed_tasks: Vec<super::super::task_bar::UiManagedTask>,
    pub(crate) tasks_drawer_expanded: bool,
    pub(crate) selected_task_id: Option<String>,
}

impl Default for AiRunUiState {
    fn default() -> Self {
        Self {
            active_runs: Vec::new(),
            background_streams: HashMap::new(),
            pending_approvals: Vec::new(),
            background_run_errors: HashMap::new(),
            background_run_paused: HashSet::new(),
            background_run_cancelled: HashSet::new(),
            active_plan: None,
            active_stage: None,
            handoff_pending: None,
            queued_messages: Vec::new(),
            queue_expanded: true,
            queue_paused_by_cancel: false,
            pending_interrupt_send: None,
            managed_tasks: Vec::new(),
            tasks_drawer_expanded: false,
            selected_task_id: None,
        }
    }
}

/// 输入框附件、粘贴文档与提及候选状态。
#[derive(Default)]
pub(crate) struct AiComposerUiState {
    pub(crate) pending_attachments: Vec<ComposerAttachment>,
    pub(crate) pasted_doc_seq: usize,
    pub(crate) mention_candidates: Vec<AiMentionCandidate>,
}
