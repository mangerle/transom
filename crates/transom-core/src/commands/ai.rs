//! AI 助手控制平面命令与事件总线 DTO。
//!
//! 设计原理（Why）：
//! - 保持 `transom-core` 轻量且不依赖 `transom-ai` / `rig-core`，仅传递界面与控制平面
//!   交互所需的结构化摘要、流式增量与审批响应。

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub use super::ai_acp::{AcpCapabilities, AcpConfigOption, AcpSelectOption};
pub use super::ai_goal::{
    AiGoal, AiGoalDraft, AiGoalLink, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason, AiGoalSummary,
    AiGoalTimelineEvent, AiGoalTimelineKind,
};
pub use super::ai_resources::{
    AiApprovalGrantDto, AiConversationResourceScope, AiResourceDiagnostic, AiResourceKind,
};
pub use super::ai_run_state::{AiRunState, AiRunStateMachine, AiRunStateTransitionError};
pub use super::ai_stage::AiRunStage;
use crate::ids::{SessionId, TabId};
use crate::model::session::HostProtection;

mod ui_action;

pub use ui_action::{AiUiActionRequest, AiWorkspaceAction, AiWorkspacePanel};

/// 托管后台任务的运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiManagedTaskStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

/// 托管后台任务摘要（由控制平面推送给 AI 面板任务中心）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiManagedTaskDto {
    pub task_id: String,
    pub kind: String,
    pub title: String,
    pub target_label: String,
    pub status: AiManagedTaskStatus,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub exit_code: Option<i32>,
    /// 关联的发起工具调用 ID（如 `delegate_task` 的 `call_id`），用于 UI 精确绑定。
    #[serde(default)]
    pub source_call_id: Option<String>,
    /// 归属的会话长期目标 ID；未绑定目标或目标已清除时为空。
    #[serde(default)]
    pub goal_id: Option<String>,
}

/// UI 请求终端上下文的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiTerminalContextKind {
    RecentBlocks { limit: usize },
    ScreenTail { lines: usize },
}

/// 单个任务计划步骤的执行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiPlanStepStatus {
    Pending,
    InProgress,
    Done,
    Failed,
}

/// 实时任务清单中的单条步骤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiPlanStepDto {
    pub text: String,
    pub status: AiPlanStepStatus,
}

/// 实时任务清单卡片快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiPlanDto {
    pub title: Option<String>,
    pub steps: Vec<AiPlanStepDto>,
    pub focus: Option<String>,
}

/// 用户对审批卡片做出的结构化裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiApprovalDecision {
    /// 仅本次允许执行。
    AllowOnce,
    /// 在当前会话中自动放行同前缀的安全/常规命令。
    AllowPrefix { prefix: String },
    /// 拒绝执行并附带修改意见，驱动 AI 立即调整方案。
    RejectWithFeedback { reason: String },
    /// 移交到交互式终端由用户手动执行，挂起等待“继续”。
    HandoffToTerminal,
}

/// 上下文统计数值的来源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiContextUsageSource {
    /// 供应商未返回可靠 prompt 用量，全部由本地模型可见上下文估算。
    #[default]
    Estimated,
    /// 总量来自供应商上报的 prompt + completion 用量，各构成占比按本地估算归一化。
    ProviderCalibrated,
}

/// 上下文窗口的 Token 构成拆解。
///
/// 不变量：在有效统计中 `used_tokens` 等于下列各分项之和：
/// `system_tokens + memory_tokens + tools_tokens + history_tokens + tool_output_tokens + image_tokens + other_tokens`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiContextBreakdownDto {
    /// 当前上下文占用总量（供应商校准或本地模型可见估算）。
    pub used_tokens: u32,
    pub system_tokens: u32,
    pub memory_tokens: u32,
    pub tools_tokens: u32,
    pub history_tokens: u32,
    pub tool_output_tokens: u32,
    /// 当前请求携带的图片估算占用。
    pub image_tokens: u32,
    /// 无法拆分的模型模板或外部 Agent 上下文占用。
    pub other_tokens: u32,
    pub context_window: u32,
    pub source: AiContextUsageSource,
}

impl AiContextBreakdownDto {
    /// 返回各分项 Token 之和。
    pub fn component_sum(&self) -> u32 {
        self.system_tokens
            .saturating_add(self.memory_tokens)
            .saturating_add(self.tools_tokens)
            .saturating_add(self.history_tokens)
            .saturating_add(self.tool_output_tokens)
            .saturating_add(self.image_tokens)
            .saturating_add(self.other_tokens)
    }
}

/// 待确认的审批卡片摘要（由控制平面发给 UI）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiApprovalDto {
    pub request_id: String,
    /// 发起本次审批的运行世代；控制器拒绝旧世代迟到的审批响应。
    pub run_generation: u64,
    /// 审批归属的会话长期目标 ID；无活跃目标时为空。
    pub goal_id: Option<String>,
    /// 发起本次审批的工具运行 ID；子 Agent 使用父运行 ID 关联 UI。
    pub owner_run_id: String,
    /// 审批所属对话；外部 MCP 请求不绑定具体对话。
    pub conversation_id: Option<String>,
    /// 审批来源的运行/任务 ID，用于控制平面定位回调。
    pub run_id: String,
    pub tool_name: String,
    pub host_label: String,
    pub protection: HostProtection,
    pub risk_label: String,
    pub is_destructive: bool,
    pub title: String,
    pub detail: String,
    pub diff_preview: Option<String>,
    pub requires_fresh_approval: bool,
    /// 建议允许的命令前缀（如 `docker ps`、`systemctl status`），为空则不显示“本会话允许同类”。
    pub suggested_prefix: Option<String>,
    /// 执行前影响说明（高危或写操作的影响面/不可逆性提示）。
    pub impact_note: Option<String>,
}

/// 已授权参与多主机协同的远端目标描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiHostTargetDto {
    pub tab_id: TabId,
    pub session_id: SessionId,
    pub host_name: String,
    pub login: String,
    pub platform: String,
    pub protection: HostProtection,
}

/// AI 请求的默认目标类型。
///
/// 该字段位于 UI 与控制平面契约中，用来显式区分“远端 SSH 会话”和“本机终端”，
/// 避免仅凭是否存在 `session_id` 推断目标类型而把本地终端误当成远端主机。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AiPromptTargetKind {
    /// 不绑定活动终端，由模型显式选择目标。
    #[default]
    Global,
    /// 跟随活动 SSH 会话。
    Ssh,
    /// 跟随活动本地终端，未显式指定远端目标时默认操作本机。
    Local,
}

/// 已执行或正在执行的工具卡片 DTO。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiToolCardDto {
    pub conversation_id: String,
    /// 工具调用归属的会话长期目标 ID；未绑定目标时为空。
    pub goal_id: Option<String>,
    /// 产生该卡片的运行 ID；独立文件还原等非运行动作允许为空。
    pub run_id: String,
    /// 同一次工具调用的唯一标识（用于进行中卡片原地刷新）。
    pub call_id: String,
    /// 完成态写入会话树后的稳定条目 ID；运行态或非会话记录卡片为空。
    pub entry_id: Option<String>,
    /// 工具是否仍在执行中（`true` 表示运行态预览，`false` 表示最终完成态）。
    pub running: bool,
    pub tool_name: String,
    pub host_label: String,
    pub risk_label: String,
    pub summary: String,
    pub output: String,
    pub ok: bool,
    pub duration_ms: u64,
    pub diff_preview: Option<String>,
    /// 远端文件写操作的目标路径（用于一键还原）。
    pub revert_target_path: Option<String>,
    /// 远端文件修改前在本机保存的快照路径（用于一键还原）。
    pub revert_backup_path: Option<String>,
}

/// 发起提问的请求载荷（装箱以保持 `AiCommand` 体积紧凑）。
#[derive(Debug, Clone)]
pub struct AiPromptRequest {
    pub run_id: String,
    pub conversation_id: Option<String>,
    pub tab_id: Option<TabId>,
    pub session_id: Option<SessionId>,
    pub target_kind: AiPromptTargetKind,
    pub host_name: Option<String>,
    pub login: Option<String>,
    pub platform: Option<String>,
    pub protection: HostProtection,
    pub model_id: String,
    pub effort: Option<String>,
    pub prompt: String,
    pub images_base64: Vec<(String, String)>,
    pub attachment_text: Option<(String, String)>,
    pub extra_hosts: Vec<AiHostTargetDto>,
    pub acp_agent_id: Option<String>,
    /// 是否处于仅只读规划（Plan）模式。
    pub plan_mode: bool,
    /// 重新生成指定助手回复时填入其条目 ID；控制平面会复用对应分支上的用户消息，
    /// 不重复追加用户条目，并把新回复写入同一条目的新分支。
    pub regenerate_from_entry_id: Option<String>,
}

/// AI 供应商凭据变更，与配置保存共同提交并在失败时补偿。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiProviderCredentialMutation {
    /// 写入或替换供应商 API Key。
    Save {
        provider_id: String,
        api_key: Zeroizing<String>,
    },
    /// 删除供应商 API Key。
    Delete { provider_id: String },
}

/// UI 发送给控制平面的 AI 命令。
#[derive(Debug, Clone)]
pub enum AiCommand {
    /// 发起一次新提问。
    SendPrompt(Box<AiPromptRequest>),
    /// 停止指定运行。
    CancelRun { run_id: String },
    /// 向控制平面核对指定运行是否仍处于活动状态（用于投递未知时人工确认）。
    ProbeRun { request_id: String, run_id: String },
    /// 用户对审批卡片做出结构化裁决。
    RespondApproval {
        request_id: String,
        run_generation: u64,
        decision: AiApprovalDecision,
    },
    /// 手动触发上下文压缩并指定保留重点。
    CompactConversation {
        conversation_id: String,
        focus_instructions: String,
    },
    /// 回滚到指定消息轮次之前（同时恢复文件备份与对话分支）。
    RollbackCheckpoint {
        conversation_id: String,
        entry_id: String,
    },
    /// 将远端指定文件一键还原至修改前快照。
    RevertRemoteFile {
        host_label: String,
        target_path: String,
        backup_path: String,
        conversation_id: Option<String>,
    },
    /// 终端内联命令生成（Ctrl+K）。
    InlineCommandAssist {
        request_id: String,
        prompt: String,
        host_label: String,
        platform: String,
    },
    /// 终端手动接管完成后恢复（或取消）挂起的 AI 运行。
    ResumeHandoff {
        run_id: String,
        terminal_output: Option<String>,
        cancelled: bool,
    },
    /// UI 回传从 `TerminalView` 采集到的命令块或屏幕输出。
    RespondTerminalContext {
        request_id: String,
        content: Option<String>,
    },
    /// UI 回传软件级动作执行结果。
    RespondAppAction {
        request_id: String,
        result: Result<String, String>,
    },
    /// 请求删除指定对话。
    DeleteConversation { conversation_id: String },
    /// 请求归档或取消归档指定对话。
    SetConversationArchived {
        conversation_id: String,
        archived: bool,
    },
    /// 请求重命名指定对话标题。
    RenameConversation {
        conversation_id: String,
        title: String,
    },
    /// 切换会话的活动分支叶节点。
    SwitchConversationBranch {
        conversation_id: String,
        leaf_entry_id: String,
    },
    /// 从指定消息节点分叉出继承此前上下文的新对话。
    ForkConversation {
        conversation_id: String,
        entry_id: String,
    },
    /// 加载指定会话的资源允许范围。
    LoadConversationResources {
        request_id: String,
        conversation_id: String,
    },
    /// 保存指定会话的资源允许范围。
    SaveConversationResources {
        request_id: String,
        conversation_id: String,
        scope: AiConversationResourceScope,
    },
    /// 列出指定会话可见的审批授权缓存。
    LoadApprovalGrants {
        request_id: String,
        conversation_id: String,
    },
    /// 撤销指定审批授权前缀。
    RevokeApprovalGrant {
        request_id: String,
        conversation_id: String,
        namespace: String,
        host_id: Option<String>,
        protection: HostProtection,
        prefix: String,
    },
    /// 清空指定会话及其子代理的全部审批授权缓存。
    ClearConversationApprovalGrants {
        request_id: String,
        conversation_id: String,
    },
    /// 加载统一资源诊断列表（技能、工具、MCP Server、ACP Agent）。
    LoadResourceDiagnostics {
        request_id: String,
        conversation_id: String,
    },
    /// 读取指定资源的完整详情。
    ReadResourceDetail {
        request_id: String,
        conversation_id: String,
        kind: AiResourceKind,
        id: String,
    },
    /// 读取全部会话目标快照；`request_id` 用于界面匹配响应。
    LoadGoals { request_id: String },
    /// 为会话创建长期目标；已存在活跃/暂停目标时拒绝，终态目标可被新目标替换。
    CreateGoal {
        conversation_id: String,
        draft: AiGoalDraft,
    },
    /// 编辑会话目标描述与预算限制。
    UpdateGoal {
        conversation_id: String,
        draft: AiGoalDraft,
    },
    /// 暂停会话目标并冻结执行时长。
    PauseGoal { conversation_id: String },
    /// 恢复已暂停的会话目标。
    ResumeGoal { conversation_id: String },
    /// 将目标标记为已完成并生成汇总。
    CompleteGoal { conversation_id: String },
    /// 用户主动停止目标并生成汇总。
    StopGoal { conversation_id: String },
    /// 清除会话目标（删除目标及其汇总）。
    ClearGoal { conversation_id: String },
    /// 将运维目标或任务单关联到会话目标。
    LinkGoalItem {
        conversation_id: String,
        kind: AiGoalLinkKind,
        id: String,
        title: String,
    },
    /// 移除会话目标的指定关联项。
    UnlinkGoalItem { conversation_id: String, id: String },
    /// 读取控制平面当前 AI 配置快照；`request_id` 用于 UI 丢弃过期响应。
    LoadSettings { request_id: String },
    /// 持久化 AI 设置；`request_id` 用于 UI 匹配成功或失败确认。
    SaveSettingsJson {
        request_id: String,
        settings_json: String,
        /// 可选凭据变更；非空时由控制平面与配置保存组成可补偿事务。
        credential: Option<AiProviderCredentialMutation>,
    },
    /// 异步持久化全局记忆或指定主机长期记忆。
    SaveMemory {
        host_id: Option<String>,
        global_markdown: Option<String>,
        host_markdown: Option<String>,
    },
    /// 向供应商端点拉取可用模型列表。
    DiscoverModels {
        request_id: String,
        provider_id: Option<String>,
        protocol: String,
        base_url: String,
        api_key: String,
    },
    /// 测试供应商端点连通性与延迟。
    TestConnection {
        request_id: String,
        provider_id: Option<String>,
        protocol: String,
        base_url: String,
        api_key: String,
    },
    /// 一键安装外部 ACP Agent CLI 工具。
    InstallAcpAgent {
        agent_id: String,
        name: String,
        install_command: String,
    },
    /// 动态探测外部 ACP Agent 的实际可用模型与当前默认模型。
    ProbeAcpModels { agent_id: String },
    /// 停止单个托管后台任务（本机子进程、远端进程组或子 Agent）。
    CancelManagedTask { task_id: String },
    /// 清理界面中已结束的托管任务记录。
    DismissManagedTask { task_id: String },
    /// 将正在运行的托管任务转入后台继续流式输出，当前工具立即返回以便主对话继续。
    DetachManagedTask { task_id: String },
    /// 向正在运行的 AI 任务注入中途引导（Steer）补充指令。
    SteerRun { run_id: String, message: String },
}

/// 单轮推理结束后的统计指标摘要。
#[derive(Debug, Clone, Default)]
pub struct AiTurnMetricsDto {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub model_duration_ms: u64,
    pub ttft_ms: Option<u64>,
    pub today_tokens: u64,
    pub month_tokens: u64,
    pub context_breakdown: Option<AiContextBreakdownDto>,
}

/// 控制平面推送给 UI 的 AI 事件。
pub use super::ai_events::AiAppEvent;
