//! 控制平面推送给 UI 的 AI 事件定义。
//!
//! 设计原理（Why）：事件枚举体量较大且与命令/DTO 分离，单独成文件避免
//! `commands/ai.rs` 随事件种类增长突破单文件维护上限。

use crate::ids::TabId;

use super::ai::{
    AiApprovalDto, AiApprovalGrantDto, AiContextBreakdownDto, AiConversationResourceScope,
    AiManagedTaskDto, AiManagedTaskStatus, AiPlanDto, AiResourceDiagnostic, AiTerminalContextKind,
    AiToolCardDto, AiTurnMetricsDto, AiUiActionRequest,
};
use super::ai_acp::{AcpCapabilities, AcpConfigOption};
use super::ai_goal::AiGoal;
use super::ai_run_state::AiRunState;
use super::ai_stage::AiRunStage;

#[derive(Debug, Clone)]
pub enum AiAppEvent {
    RunStarted {
        run_id: String,
        conversation_id: String,
        title: String,
        /// 本轮用户消息落盘后的真实条目 ID，用于实时支持按轮次 Checkpoint 回滚。
        user_entry_id: String,
    },
    TextDelta {
        run_id: String,
        conversation_id: String,
        delta: String,
    },
    ReasoningDelta {
        run_id: String,
        conversation_id: String,
        delta: String,
    },
    TurnEnd {
        run_id: String,
        conversation_id: String,
        reasoning: String,
        text: String,
        /// 推理块落盘后的稳定条目 ID；无推理内容时为空。
        reasoning_entry_id: Option<String>,
        /// 助手正文落盘后的稳定条目 ID；无正文时为空。
        text_entry_id: Option<String>,
        tokens_per_sec: Option<f32>,
        metrics: AiTurnMetricsDto,
    },
    ToolCard(AiToolCardDto),
    ApprovalRequested(AiApprovalDto),
    TerminalContextRequested {
        request_id: String,
        tab_id: TabId,
        kind: AiTerminalContextKind,
    },
    /// 请求 UI 执行软件级动作（切换标签/面板、连接会话、操作转发或传输队列等）。
    AppActionRequested {
        request_id: String,
        action: AiUiActionRequest,
    },
    RunFinished {
        run_id: String,
        conversation_id: String,
        error: Option<String>,
        /// 是否因用户取消或异常中断而结束（用于决定是否暂停自动出队）。
        cancelled: bool,
        /// 是否因达到轮次预算而暂停；暂停后保留会话并允许用户继续运行。
        paused: bool,
    },
    /// 控制平面当前配置快照；加载失败时仍会返回默认配置，并通过 `error` 说明原因。
    SettingsSnapshot {
        request_id: String,
        settings_json: Option<String>,
        revision: u64,
        error: Option<String>,
    },
    /// AI 配置保存结果；`revision` 为保存后的当前版本。
    SettingsSaved {
        request_id: String,
        revision: u64,
        error: Option<String>,
    },
    ModelsDiscovered {
        request_id: String,
        models: Vec<(String, Option<u32>)>,
        error: Option<String>,
    },
    ConnectionTested {
        request_id: String,
        ok: bool,
        detail: String,
    },
    PlanUpdated {
        run_id: String,
        conversation_id: String,
        plan: AiPlanDto,
    },
    /// 运行阶段变化；界面据此展示具体进度与慢响应提示。
    StageChanged {
        run_id: String,
        conversation_id: String,
        stage: AiRunStage,
    },
    /// 运行生命周期状态变化（已接收/准备/执行/结算/取消等待确认）。
    RunStateChanged {
        run_id: String,
        conversation_id: String,
        state: AiRunState,
    },
    /// 对运行存在性的核对结果；`active` 为 true 表示节点仍在执行该运行。
    RunStateProbed {
        request_id: String,
        run_id: String,
        active: bool,
    },
    /// 目标快照更新；`goal` 为 None 表示目标已清除。
    GoalUpdated {
        conversation_id: String,
        goal: Option<AiGoal>,
    },
    /// 启动时或响应读取请求返回的全部会话目标快照。
    GoalsLoaded {
        request_id: String,
        goals: Vec<AiGoal>,
        error: Option<String>,
    },
    /// 目标命令执行失败的中文原因。
    GoalActionFailed {
        conversation_id: Option<String>,
        error: String,
    },
    /// 会话活动分支切换结果；`error` 非空表示切换失败。
    ConversationBranchSwitched {
        conversation_id: String,
        leaf_entry_id: String,
        error: Option<String>,
    },
    /// 会话已从指定消息分叉出新对话。
    ConversationForked {
        source_conversation_id: String,
        new_conversation_id: String,
        title: String,
    },
    /// 会话分叉失败的中文原因。
    ConversationForkFailed {
        conversation_id: String,
        error: String,
    },
    /// 会话资源允许范围加载结果。
    ConversationResourcesLoaded {
        request_id: String,
        conversation_id: String,
        scope: Option<AiConversationResourceScope>,
        error: Option<String>,
    },
    /// 会话资源允许范围保存结果。
    ConversationResourcesUpdated {
        conversation_id: String,
        scope: Option<AiConversationResourceScope>,
        error: Option<String>,
    },
    /// 当前会话可见审批授权缓存列表。
    ApprovalGrantsLoaded {
        request_id: String,
        conversation_id: String,
        grants: Vec<AiApprovalGrantDto>,
        error: Option<String>,
    },
    /// 统一资源诊断列表。
    ResourceDiagnosticsLoaded {
        request_id: String,
        conversation_id: String,
        items: Vec<AiResourceDiagnostic>,
        error: Option<String>,
    },
    /// 单个资源详情读取结果。
    ResourceDetailLoaded {
        request_id: String,
        content: Option<String>,
        error: Option<String>,
    },
    AcpInstallStatus {
        agent_id: String,
        running: bool,
        ok: Option<bool>,
        detail: String,
    },
    AcpModelsProbed {
        agent_id: String,
        current_model: Option<String>,
        models: Vec<String>,
        config_options: Vec<AcpConfigOption>,
        capabilities: Option<AcpCapabilities>,
        warnings: Vec<String>,
        error: Option<String>,
    },
    ManagedTaskStarted(AiManagedTaskDto),
    ManagedTaskOutput {
        task_id: String,
        chunk: String,
    },
    ManagedTaskFinished {
        task_id: String,
        status: AiManagedTaskStatus,
        exit_code: Option<i32>,
        summary: String,
    },
    ContextCompacted {
        conversation_id: String,
        summary: String,
        /// 压缩完成后重新计算的上下文统计快照。
        context_breakdown: Option<AiContextBreakdownDto>,
    },
    ConversationRolledBack {
        conversation_id: String,
        restored_files: usize,
        summary: String,
    },
    InlineCommandResult {
        request_id: String,
        command: Option<String>,
        explanation: String,
        error: Option<String>,
    },
    TerminalHandoffRequested {
        run_id: String,
        host_label: String,
        command: String,
    },
    /// 后台异步子 Agent 执行完成后推送通知，用于自动唤醒主会话继续汇总。
    SubagentCompleted {
        conversation_id: String,
        subagent_id: String,
        title: String,
        ok: bool,
        summary: String,
    },
}
