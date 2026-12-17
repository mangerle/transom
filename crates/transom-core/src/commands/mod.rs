//! 应用顶层命令与事件总线定义。
//!
//! 顶层总线划分为分领域子枚举，各个业务子系统可独立引用或处理其专属子枚举，
//! 降低跨 crate 编译依赖与巨型 match 分支。

mod ai;
mod ai_acp;
mod ai_events;
mod ai_goal;
mod ai_goal_state;
mod ai_resources;
mod ai_run_state;
mod ai_stage;
mod domain_commands;
mod domain_events;
mod git;

pub use ai::{
    AcpCapabilities, AcpConfigOption, AcpSelectOption, AiAppEvent, AiApprovalDecision,
    AiApprovalDto, AiCommand, AiContextBreakdownDto, AiContextUsageSource, AiGoal, AiGoalDraft,
    AiGoalLink, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason, AiGoalSummary, AiGoalTimelineEvent,
    AiGoalTimelineKind, AiHostTargetDto, AiManagedTaskDto, AiManagedTaskStatus, AiPlanDto,
    AiPlanStepDto, AiPlanStepStatus, AiPromptRequest, AiPromptTargetKind,
    AiProviderCredentialMutation, AiRunStage, AiRunState, AiRunStateMachine,
    AiRunStateTransitionError, AiTerminalContextKind, AiToolCardDto, AiTurnMetricsDto,
    AiUiActionRequest, AiWorkspaceAction, AiWorkspacePanel,
};
pub use ai_resources::{
    AiApprovalGrantDto, AiConversationResourceScope, AiMcpServerConfig, AiPanelCapability,
    AiResourceDiagnostic, AiResourceKind, AiToolCatalogEntry, BUILTIN_TOOL_CATALOG,
};

pub use domain_commands::{
    ConnectParams, ContainerCommand, ForwardCommand, HostCommand, SftpCommand, SyncCommand,
    TerminalCommand, ZmodemCommand,
};
pub use domain_events::{
    ContainerAppEvent, DeepLinkRequest, ForwardAppEvent, HostAppEvent, SftpAppEvent, SyncAppEvent,
    TerminalAppEvent, ZmodemAppEvent,
};
pub use git::{GitAppEvent, GitCommand, GitShelfOperation};

/// 应用顶层命令：按业务领域划分为子枚举。
pub enum AppCommand {
    Terminal(TerminalCommand),
    Sftp(SftpCommand),
    Forward(ForwardCommand),
    Host(HostCommand),
    Sync(Box<SyncCommand>),
    Zmodem(ZmodemCommand),
    /// 容器命令体量明显大于其它领域，装箱避免整个 AppCommand 被撑大。
    Container(Box<ContainerCommand>),
    Git(GitCommand),
    Ai(Box<AiCommand>),
}

impl From<TerminalCommand> for AppCommand {
    fn from(cmd: TerminalCommand) -> Self {
        Self::Terminal(cmd)
    }
}

impl From<SftpCommand> for AppCommand {
    fn from(cmd: SftpCommand) -> Self {
        Self::Sftp(cmd)
    }
}

impl From<ForwardCommand> for AppCommand {
    fn from(cmd: ForwardCommand) -> Self {
        Self::Forward(cmd)
    }
}

impl From<HostCommand> for AppCommand {
    fn from(cmd: HostCommand) -> Self {
        Self::Host(cmd)
    }
}

impl From<SyncCommand> for AppCommand {
    fn from(cmd: SyncCommand) -> Self {
        Self::Sync(Box::new(cmd))
    }
}

impl From<ZmodemCommand> for AppCommand {
    fn from(cmd: ZmodemCommand) -> Self {
        Self::Zmodem(cmd)
    }
}

impl From<ContainerCommand> for AppCommand {
    fn from(cmd: ContainerCommand) -> Self {
        Self::Container(Box::new(cmd))
    }
}

impl From<GitCommand> for AppCommand {
    fn from(cmd: GitCommand) -> Self {
        Self::Git(cmd)
    }
}

impl From<AiCommand> for AppCommand {
    fn from(cmd: AiCommand) -> Self {
        Self::Ai(Box::new(cmd))
    }
}

/// 应用顶层事件：按业务领域划分为子枚举。
pub enum AppEvent {
    Terminal(TerminalAppEvent),
    Sftp(SftpAppEvent),
    Forward(ForwardAppEvent),
    Host(HostAppEvent),
    Sync(SyncAppEvent),
    Zmodem(ZmodemAppEvent),
    Container(ContainerAppEvent),
    Git(GitAppEvent),
    Ai(Box<AiAppEvent>),
    DeepLink { request: DeepLinkRequest },
}

impl From<TerminalAppEvent> for AppEvent {
    fn from(event: TerminalAppEvent) -> Self {
        Self::Terminal(event)
    }
}

impl From<SftpAppEvent> for AppEvent {
    fn from(event: SftpAppEvent) -> Self {
        Self::Sftp(event)
    }
}

impl From<ForwardAppEvent> for AppEvent {
    fn from(event: ForwardAppEvent) -> Self {
        Self::Forward(event)
    }
}

impl From<HostAppEvent> for AppEvent {
    fn from(event: HostAppEvent) -> Self {
        Self::Host(event)
    }
}

impl From<SyncAppEvent> for AppEvent {
    fn from(event: SyncAppEvent) -> Self {
        Self::Sync(event)
    }
}

impl From<ZmodemAppEvent> for AppEvent {
    fn from(event: ZmodemAppEvent) -> Self {
        Self::Zmodem(event)
    }
}

impl From<ContainerAppEvent> for AppEvent {
    fn from(event: ContainerAppEvent) -> Self {
        Self::Container(event)
    }
}

impl From<GitAppEvent> for AppEvent {
    fn from(event: GitAppEvent) -> Self {
        Self::Git(event)
    }
}

impl From<AiAppEvent> for AppEvent {
    fn from(event: AiAppEvent) -> Self {
        Self::Ai(Box::new(event))
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SystemStats {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    /// 根目录占用；多挂载点明细见 `filesystems`，该字段保留给状态栏。
    pub disk_used_bytes: u64,
    pub disk_total_bytes: u64,
    pub uptime_secs: u64,
    pub os_name: String,
    /// 系统平均负载：(1分钟, 5分钟, 15分钟)。
    #[serde(default)]
    pub load_avg: (f32, f32, f32),
    /// CPU 等待 I/O 时间百分比。
    #[serde(default)]
    pub cpu_iowait_percent: f32,
    /// CPU 系统态占用百分比。
    #[serde(default)]
    pub cpu_system_percent: f32,
    /// CPU 用户态占用百分比。
    #[serde(default)]
    pub cpu_user_percent: f32,
    /// 交换分区已用字节。
    #[serde(default)]
    pub swap_used_bytes: u64,
    /// 交换分区总字节。
    #[serde(default)]
    pub swap_total_bytes: u64,
    /// 每个逻辑核心的使用率；旧配置或首轮采样时为空。
    #[serde(default)]
    pub cpu_cores: Vec<crate::protocol::system_stats::CoreUsage>,
    /// 全部真实挂载点的占用明细。
    #[serde(default)]
    pub filesystems: Vec<crate::protocol::system_stats::FilesystemUsage>,
    /// 每块非回环网卡的本轮速率。
    #[serde(default)]
    pub interfaces: Vec<crate::protocol::system_stats::InterfaceRate>,
    /// 监听端口明细。
    #[serde(default)]
    pub ports: Vec<crate::protocol::system_stats::PortListeningInfo>,
    /// 异常崩溃的 Systemd 服务。
    #[serde(default)]
    pub failed_services: Vec<crate::protocol::system_stats::FailedServiceInfo>,
    /// 近期内核 OOM 警报。
    #[serde(default)]
    pub recent_oom: Option<crate::protocol::system_stats::OomAlert>,
    /// 当前数据源实际支持的能力；缺失能力不得用零值伪装成真实数据。
    #[serde(default)]
    pub capabilities: SystemStatsCapabilities,
}

/// 系统统计的能力边界。
///
/// Linux `/proc` 与 systemd 诊断能提供完整信息，跨平台宿主采样器则只能
/// 提供通用资源指标。显式建模后，界面可以隐藏不存在的明细，而不是把
/// “未采集”显示成 0 或“无数据”。
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SystemStatsCapabilities {
    /// 是否提供整机资源指标（CPU、内存、磁盘、网络）。
    ///
    /// 远端采样依赖 Linux 的 `/proc`，连到 macOS 或 Windows 主机时这些数据
    /// 无从取得；能力位为 false 时界面显示“指标不可用”，而不是把零值当作
    /// 真实占用。本机采样走 `sysinfo`，三个平台都为 true。
    /// 旧版载荷没有该字段时按 false 解析：宁可显示不可用，也不伪造零值。
    #[serde(default)]
    pub resource_metrics: bool,
    /// 是否提供用户态、系统态与 I/O 等待拆分。
    ///
    /// 细分来自 `/proc/stat` 的 jiffies 累计值；解析不到时与
    /// [`Self::resource_metrics`] 一起为 false。
    pub cpu_breakdown: bool,
    /// 是否提供系统平均负载。
    ///
    /// Windows 内核没有 load average 这一指标：本机采样按平台能力位关闭；
    /// 远端采样该指标来自 `/proc/loadavg`（或 `uptime` 的 `load average:`
    /// 段），由解析成败决定——远程 Windows 主机没有这两个来源，能力位随之为
    /// false。界面据此隐藏负载行，避免把“平台不支持/采集不到”显示成“负载为 0”。
    /// 旧版载荷没有该字段时按 false 解析，宁可少显示也不要伪造零值。
    #[serde(default)]
    pub load_average: bool,
    /// 是否提供监听端口、systemd 失败服务与内核 OOM 诊断。
    ///
    /// 只有采样输出里真的出现诊断段（`__PORTS__` / `__SERVICES__`）时才为 true。
    /// 非 Linux 主机拿不到这些数据，若仍置 true，界面会把“采集不到”渲染成
    /// 空列表，而空列表在语义上是“零个失败服务”——那是假阴性，比不显示更糟。
    pub linux_diagnostics: bool,
}
