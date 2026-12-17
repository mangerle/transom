//! AI 助手面板的基础状态枚举、会话摘要与聊天消息项类型定义。

use std::sync::Arc;
use std::time::Instant;

use gpui_kit::RenderImage;
use transom_core::{AiPromptTargetKind, AiRunStateMachine, HostProtection, SessionId, TabId};

use super::markdown_blocks::StreamingMarkdownCache;

/// 活动终端会话的连接类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveAiSessionKind {
    /// 远端 SSH 会话。
    Ssh,
    /// 本机终端。
    Local,
}

/// 外壳单向注入的活动终端摘要（没有可跟随终端时为 `None`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveAiSessionInfo {
    pub(crate) kind: ActiveAiSessionKind,
    pub(crate) tab_id: TabId,
    pub(crate) session_id: SessionId,
    pub(crate) host_name: String,
    pub(crate) login: String,
    pub(crate) platform: String,
    pub(crate) protection: HostProtection,
    pub(crate) connected: bool,
}

impl ActiveAiSessionInfo {
    /// 转换为控制平面请求的显式目标类型。
    pub(crate) fn prompt_target_kind(&self) -> AiPromptTargetKind {
        match self.kind {
            ActiveAiSessionKind::Ssh => AiPromptTargetKind::Ssh,
            ActiveAiSessionKind::Local => AiPromptTargetKind::Local,
        }
    }

    /// 返回主机记忆使用的稳定作用域 ID。
    ///
    /// 本地终端标签每次创建都会生成新的会话 ID，但本机记忆应在多个本地标签间复用，
    /// 因此统一使用稳定的 `local`，避免记忆按临时标签碎片化。
    pub(crate) fn memory_scope_id(&self) -> String {
        match self.kind {
            ActiveAiSessionKind::Ssh => self.session_id.to_string(),
            ActiveAiSessionKind::Local => "local".to_owned(),
        }
    }
}

/// 当前 AI 运行的显式身份与生命周期状态。
#[derive(Clone, Debug)]
pub(crate) struct ActiveAiRun {
    pub(crate) run_id: String,
    /// 新对话在收到 `RunStarted` 前尚不知道真实会话 ID。
    pub(crate) conversation_id: Option<String>,
    pub(crate) started_at: Instant,
    /// 运行生命周期状态机（已接收/准备/执行/结算/取消确认/终态）。
    pub(crate) state: AiRunStateMachine,
    /// 用户已切换/新建会话而脱离原运行视图时置为 true，防止旧运行事件篡改新视图。
    pub(crate) detached: bool,
    /// 属于该运行的任务进度计划。
    pub(crate) active_plan: Option<transom_core::AiPlanDto>,
    /// 属于该运行的当前运行阶段。
    pub(crate) active_stage: Option<transom_core::AiRunStage>,
    /// 已提交但尚未收到节点启动确认的在途投递草稿。
    pub(crate) pending_delivery: Option<super::queue::PendingPromptDelivery>,
    /// 属于该运行的排队发送消息。
    pub(crate) queued_messages: Vec<super::queue::QueuedPrompt>,
    pub(crate) queue_paused_by_cancel: bool,
    pub(crate) pending_interrupt_send: Option<super::queue::QueuedPrompt>,
    /// 发起该运行时使用的模型名称（后台流式事件渲染用）。
    pub(crate) active_model_name: Option<String>,
}

/// 面板右侧抽屉视图模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AiDrawerTab {
    #[default]
    Chat,
    History,
    Config,
    Memory,
    Skills,
    Goal,
    Resources,
}

/// 设置抽屉顶部分区标签。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AiConfigSection {
    #[default]
    Models,
    General,
    PolicyHooks,
}

/// AI 主目标会话选择模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AiTargetMode {
    /// 默认跟随工作区当前激活的标签页。
    #[default]
    FollowActiveTab,
    /// 强制使用全局上下文，不绑定任何主机。
    GlobalOnly,
    /// 手动锁定到指定标签页对应的已连接会话。
    PinnedTab(TabId),
}

/// 底部控制条当前展开的浮层菜单。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AiActivePopup {
    #[default]
    None,
    TargetSession,
    Backend,
    Mode,
    Model,
    SessionStats,
    TokenUsage,
    ContextUsage,
}

/// 用户消息中携带的单张图片缩略图与原始 Base64 载荷。
#[derive(Clone, Debug)]
pub(crate) struct UiChatImage {
    pub(crate) base64: String,
    pub(crate) thumb: Option<Arc<RenderImage>>,
}

/// 用户消息投递与首字接收的短暂视觉状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum UserMessageDelivery {
    /// 已确认或历史消息，不展示瞬态状态。
    #[default]
    None,
    /// 已提交到控制平面命令通道，等待节点接收。
    Submitted,
    /// 节点已接收并登记运行，等待开始执行。
    Accepted,
    /// 节点已开始执行该轮，等待首个输出。
    Running,
    /// 提交后超过确认时限仍未收到节点启动事件，等待用户核对。
    Unknown,
}

/// 会话分支切换器中展示的分支摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConversationBranchInfo {
    pub(crate) leaf_entry_id: String,
    pub(crate) label: String,
    pub(crate) active: bool,
}

/// 消息流中的单条展示项。
#[derive(Clone, Debug)]
pub(crate) enum UiChatItem {
    UserText {
        id: String,
        text: String,
        images: Vec<UiChatImage>,
        timestamp: Option<chrono::DateTime<chrono::Utc>>,
        delivery: UserMessageDelivery,
    },
    Reasoning {
        id: String,
        text: String,
        streaming: bool,
    },
    AssistantText {
        id: String,
        text: String,
        model: Option<String>,
        tokens_per_sec: Option<f32>,
        streaming: bool,
        /// 增量 Markdown 分段缓存（流式过程中仅重解析未闭合尾部，定稿后直接复用）。
        cached_segments: Option<StreamingMarkdownCache>,
    },
    ToolCard {
        id: String,
        call_id: String,
        /// 工具调用归属的会话长期目标 ID；未绑定目标时为空。
        goal_id: Option<String>,
        running: bool,
        tool_name: String,
        host_label: String,
        risk_label: String,
        summary: String,
        output: String,
        ok: bool,
        duration_ms: u64,
        diff_preview: Option<String>,
        revert_target_path: Option<String>,
        revert_backup_path: Option<String>,
    },
    /// 审批决策或权限变更的轻量化单行审计锚点。
    AuditNotice {
        id: String,
        approved: bool,
        label: String,
        host_label: String,
    },
}

/// 面板导航、弹层、错误与暂停提示状态。
pub(crate) struct AiViewUiState {
    pub(crate) drawer: AiDrawerTab,
    pub(crate) config_section: AiConfigSection,
    pub(crate) active_popup: AiActivePopup,
    pub(crate) status_panel_expanded: bool,
    pub(crate) status_error: Option<String>,
    pub(crate) status_paused: bool,
    /// 当前对话最近一次运行是否以用户取消结束，用于独立取消视觉状态。
    pub(crate) status_cancelled: bool,
}

impl Default for AiViewUiState {
    fn default() -> Self {
        Self {
            drawer: AiDrawerTab::Chat,
            config_section: AiConfigSection::Models,
            active_popup: AiActivePopup::None,
            status_panel_expanded: true,
            status_error: None,
            status_paused: false,
            status_cancelled: false,
        }
    }
}

impl AiViewUiState {
    /// 清除普通错误与可恢复暂停提示，开始新的会话或任务时调用。
    pub(crate) fn clear_status(&mut self) {
        self.status_error = None;
        self.status_paused = false;
        self.status_cancelled = false;
    }
}
