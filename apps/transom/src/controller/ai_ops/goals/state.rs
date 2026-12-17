//! 会话目标服务的共享类型、运行归属表与纯预算辅助函数。

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use transom_core::{AiGoal, AiGoalStopReason};

/// 当前 UNIX 毫秒时间戳；系统时钟异常时饱和到 0，不触发 panic。
pub(in crate::controller) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 运行与目标的归属关系。
#[derive(Clone)]
pub(in crate::controller) struct GoalRunLink {
    pub(in crate::controller) conversation_id: String,
}

#[derive(Default)]
pub(in crate::controller) struct GoalState {
    pub(in crate::controller) goals: HashMap<String, AiGoal>,
    pub(in crate::controller) run_links: HashMap<String, GoalRunLink>,
}

/// 运行开始时的目标判定结果。
pub(in crate::controller) enum BeginRunOutcome {
    /// 会话未绑定目标或目标已结束，本次运行不归属目标。
    Unbound,
    /// 运行成功归属活跃目标，携带注入模型的上下文。
    Attributed {
        goal_id: String,
        prompt: Option<String>,
    },
    /// 目标处于暂停状态，拒绝开始新的目标轮次。
    Rejected { message: String },
    /// 启动前发现预算已耗尽，目标已自动停止。
    Stopped { goal: Box<AiGoal>, message: String },
    /// 读取或持久化目标状态失败。
    Failed { message: String },
}

/// 一次目标状态变更需要取消的活动运行 ID 列表。
pub(in crate::controller) struct GoalMutation {
    pub(in crate::controller) goal: Option<AiGoal>,
    pub(in crate::controller) cancel_run_ids: Vec<String>,
}

/// 预算到期自动停止的目标及需要取消的运行。
pub(in crate::controller) struct ExpiredGoals {
    pub(in crate::controller) goals: Vec<AiGoal>,
    pub(in crate::controller) cancel_run_ids: Vec<String>,
}

pub(in crate::controller) fn has_active_runs(state: &GoalState, conversation_id: &str) -> bool {
    state
        .run_links
        .values()
        .any(|link| link.conversation_id == conversation_id)
}

/// 轮次上限必须等当前运行结束后再判定，避免最后一轮刚开始就被预算守护提前停止；
/// 时长上限与在途运行无关，到期即停止。
pub(in crate::controller) fn budget_reason_for_goal(
    goal: &AiGoal,
    now_ms: u64,
    no_active_runs: bool,
) -> Option<AiGoalStopReason> {
    if let Some(limit_secs) = goal.max_duration_secs
        && limit_secs > 0
        && goal.elapsed_ms(now_ms) >= limit_secs.saturating_mul(1000)
    {
        return Some(AiGoalStopReason::MaxDuration { limit_secs });
    }
    if no_active_runs
        && let Some(limit) = goal.max_turns
        && limit > 0
        && goal.turns_used >= limit
    {
        return Some(AiGoalStopReason::MaxTurns { limit });
    }
    None
}

pub(in crate::controller) fn run_ids_for_conversation(
    state: &GoalState,
    conversation_id: &str,
) -> Vec<String> {
    state
        .run_links
        .iter()
        .filter(|(_, link)| link.conversation_id == conversation_id)
        .map(|(run_id, _)| run_id.clone())
        .collect()
}

pub(in crate::controller) fn goal_for_run_mut<'a>(
    state: &'a mut GoalState,
    run_id: &str,
) -> Option<&'a mut AiGoal> {
    let conversation_id = state.run_links.get(run_id)?.conversation_id.clone();
    state.goals.get_mut(&conversation_id)
}
