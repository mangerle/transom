//! 会话长期目标（Goal）契约与纯状态模型。
//!
//! 设计原理（Why）：
//! - 目标属于会话级领域实体，独立于聊天消息与运行状态，避免目标状态污染普通消息流；
//! - 状态迁移、活跃时长累计（暂停期间冻结）、轮次/时长预算判断与汇总生成全部收敛到
//!   本模块的纯方法中，控制平面、存储层与界面共享同一套规则，便于直接单元测试；
//! - 时间使用毫秒时间戳并在暂停时把活跃区间累加到 `executed_ms`，恢复后重新开启活跃
//!   区间，因此暂停期间不会计入执行时长，且跨进程恢复时不会重复计时。

use serde::{Deserialize, Serialize};

/// 单个目标时间线最大保留条目数，防止长期任务无限增长。
pub const MAX_GOAL_TIMELINE_EVENTS: usize = 48;
/// 单个目标允许关联的运维目标/任务单上限。
pub const MAX_GOAL_LINKS: usize = 32;

/// 会话目标的生命周期状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGoalStatus {
    /// 目标处于执行中，活跃时间持续累计。
    Active,
    /// 目标已暂停，活跃时间冻结且不允许启动新的目标轮次。
    Paused,
    /// 目标已由用户确认完成。
    Completed,
    /// 目标被用户停止或因预算上限自动停止。
    Stopped,
}

impl AiGoalStatus {
    /// 是否为终态（完成或停止）。终态目标不再受预算计时影响。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped)
    }
}

/// 目标停止原因（用于界面展示与汇总说明）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AiGoalStopReason {
    /// 用户主动停止目标。
    UserStopped,
    /// 达到目标最大轮次上限自动停止。
    MaxTurns { limit: u32 },
    /// 达到目标最大执行时长上限自动停止。
    MaxDuration { limit_secs: u64 },
}

impl AiGoalStopReason {
    /// 生成中文汇总描述。
    pub fn summary_text(&self) -> String {
        match self {
            Self::UserStopped => "用户主动停止".to_owned(),
            Self::MaxTurns { limit } => format!("已达到最大轮次上限（{limit} 轮）"),
            Self::MaxDuration { limit_secs } => {
                format!("已达到最大执行时长上限（{limit_secs} 秒）")
            }
        }
    }
}

/// 目标时间线的状态事件类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGoalTimelineKind {
    /// 目标已开始。
    Started,
    /// 目标进入一次执行轮次或恢复执行（进行中）。
    Active,
    /// 目标已暂停。
    Paused,
    /// 目标已完成。
    Completed,
    /// 目标已停止。
    Stopped,
}

/// 目标时间线上的单条独立状态记录。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoalTimelineEvent {
    pub kind: AiGoalTimelineKind,
    pub at_ms: u64,
    #[serde(default)]
    pub detail: Option<String>,
}

/// 可关联到会话目标的运维目标或任务单。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGoalLinkKind {
    /// 运维目标（例如巡检/变更目标单）。
    OperationGoal,
    /// 任务单（例如问题工单、部署任务单）。
    TaskTicket,
}

/// 会话目标关联的外部运维目标或任务单引用。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoalLink {
    pub kind: AiGoalLinkKind,
    pub id: String,
    pub title: String,
    pub added_at_ms: u64,
}

/// 会话目标创建/编辑草稿。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoalDraft {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub expected_outcome: String,
    #[serde(default)]
    pub constraints: String,
    #[serde(default)]
    pub acceptance_criteria: String,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
}

impl AiGoalDraft {
    /// 校验并规范化目标草稿；空标题或非法预算返回中文错误。
    pub fn normalized(&self) -> Result<Self, String> {
        let title = self.title.trim();
        if title.is_empty() {
            return Err("目标标题不能为空".to_owned());
        }
        if self.max_turns == Some(0) {
            return Err("目标最大轮次必须大于 0".to_owned());
        }
        if self.max_duration_secs == Some(0) {
            return Err("目标最大执行时长必须大于 0 秒".to_owned());
        }
        Ok(Self {
            title: title.to_owned(),
            expected_outcome: self.expected_outcome.trim().to_owned(),
            constraints: self.constraints.trim().to_owned(),
            acceptance_criteria: self.acceptance_criteria.trim().to_owned(),
            max_turns: self.max_turns,
            max_duration_secs: self.max_duration_secs,
        })
    }
}

/// 目标结束时的结构化汇总。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoalSummary {
    pub text: String,
    pub duration_ms: u64,
    pub turns_used: u32,
    pub tool_calls: u32,
    pub approvals: u32,
    pub subtasks: u32,
    #[serde(default)]
    pub link_count: u32,
    pub finished_at_ms: u64,
}

/// 长期目标上一轮的进度检查点（用于跨轮续跑恢复上下文）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoalProgress {
    /// 最近一轮有效进展摘要（截断至 2000 字符）。
    #[serde(default)]
    pub summary: String,
    /// 进度对应的会话条目 ID，便于回溯原始回复。
    #[serde(default)]
    pub last_entry_id: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// 会话长期目标完整状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiGoal {
    pub goal_id: String,
    pub conversation_id: String,
    pub title: String,
    #[serde(default)]
    pub expected_outcome: String,
    #[serde(default)]
    pub constraints: String,
    #[serde(default)]
    pub acceptance_criteria: String,
    pub status: AiGoalStatus,
    #[serde(default)]
    pub stop_reason: Option<AiGoalStopReason>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
    #[serde(default)]
    pub turns_used: u32,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub approvals: u32,
    #[serde(default)]
    pub subtasks: u32,
    #[serde(default)]
    pub executed_ms: u64,
    #[serde(default)]
    pub active_since_ms: Option<u64>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub timeline: Vec<AiGoalTimelineEvent>,
    #[serde(default)]
    pub links: Vec<AiGoalLink>,
    #[serde(default)]
    pub progress: Option<AiGoalProgress>,
    #[serde(default)]
    pub summary: Option<AiGoalSummary>,
}
