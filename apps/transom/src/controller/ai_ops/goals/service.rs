//! 会话长期目标的服务层：内存快照、持久化、预算判断与运行归属跟踪。
//!
//! 设计原理（Why）：
//! - 目标需要被用户命令、运行事件泵、子 Agent 与后台预算守护任务并发访问，因此用
//!   `tokio::sync::Mutex` 串行化目标状态变更（磁盘写入在临界区内以 `spawn_blocking`
//!   执行，避免阻塞异步运行时）；
//! - 目标统计（工具/审批/子任务）只修改内存并在轮次结束时统一落盘，减少高频磁盘写入；
//! - 所有持久化失败都会回滚内存状态并返回中文错误，由调用方显式通知界面，绝不静默吞错。

use std::sync::Arc;

use tokio::sync::Mutex;
use transom_core::{AiGoal, AiGoalDraft, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason};
use transom_store::AiStore;

use super::state::{
    BeginRunOutcome, ExpiredGoals, GoalMutation, GoalRunLink, GoalState, budget_reason_for_goal,
    goal_for_run_mut, has_active_runs, now_epoch_ms, run_ids_for_conversation,
};

/// AI 会话目标服务（可克隆共享，内部状态与数据库句柄统一持有）。
#[derive(Clone)]
pub(in crate::controller) struct AiGoalService {
    inner: Arc<GoalServiceInner>,
}

struct GoalServiceInner {
    store: Arc<AiStore>,
    state: Mutex<GoalState>,
    startup_error: Mutex<Option<String>>,
}

impl AiGoalService {
    /// 从 SQLite 加载全部会话目标；活跃目标在重启后从当前时刻继续计时，不把停机时间计入执行时长。
    pub(in crate::controller) async fn load(store: Arc<AiStore>) -> Self {
        let service = Self {
            inner: Arc::new(GoalServiceInner {
                store,
                state: Mutex::new(GoalState::default()),
                startup_error: Mutex::new(None),
            }),
        };
        if let Err(error) = service.load_initial(now_epoch_ms()).await {
            log::error!("加载会话长期目标失败: {error}");
            *service.inner.startup_error.lock().await = Some(error);
        }
        service
    }

    async fn load_initial(&self, now_ms: u64) -> Result<(), String> {
        let store = self.inner.store.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mut goals = store
                .load_all_conversation_goals()
                .map_err(|err| err.to_string())?;
            let mut changed = Vec::new();
            for goal in &mut goals {
                if goal.status == AiGoalStatus::Active {
                    // 重启期间不计入活跃时长：丢弃上次活跃起点到现在的差值并从当前时刻重新开始。
                    goal.active_since_ms = Some(now_ms);
                    goal.updated_at_ms = now_ms;
                    goal.revision = goal.revision.saturating_add(1);
                    changed.push(goal.clone());
                }
            }
            for goal in &changed {
                store
                    .save_conversation_goal(goal)
                    .map_err(|err| err.to_string())?;
            }
            Ok::<_, String>(goals)
        })
        .await
        .map_err(|err| format!("加载会话目标的后台任务异常结束: {err}"))??;
        let mut state = self.inner.state.lock().await;
        state.goals = loaded
            .into_iter()
            .map(|goal| (goal.conversation_id.clone(), goal))
            .collect();
        Ok(())
    }

    async fn persist_goal(&self, goal: &AiGoal) -> Result<(), String> {
        let store = self.inner.store.clone();
        let goal = goal.clone();
        tokio::task::spawn_blocking(move || {
            store
                .save_conversation_goal(&goal)
                .map_err(|err| err.to_string())
        })
        .await
        .map_err(|err| format!("保存会话目标的后台任务异常结束: {err}"))?
    }

    async fn delete_persisted(&self, conversation_id: &str) -> Result<(), String> {
        let store = self.inner.store.clone();
        let conversation_id = conversation_id.to_owned();
        tokio::task::spawn_blocking(move || {
            store
                .delete_conversation_goal(&conversation_id)
                .map_err(|err| err.to_string())
        })
        .await
        .map_err(|err| format!("删除会话目标的后台任务异常结束: {err}"))?
    }

    /// 返回全部目标快照与启动加载错误（若存在）。
    pub(in crate::controller) async fn snapshot(&self) -> (Vec<AiGoal>, Option<String>) {
        let state = self.inner.state.lock().await;
        let goals = state.goals.values().cloned().collect();
        let error = self.inner.startup_error.lock().await.clone();
        (goals, error)
    }

    /// 为指定会话创建新目标；已有活跃/暂停目标时拒绝，终态目标可被新目标替换。
    pub(in crate::controller) async fn create(
        &self,
        conversation_id: &str,
        draft: &AiGoalDraft,
        now_ms: u64,
    ) -> Result<AiGoal, String> {
        let mut state = self.inner.state.lock().await;
        let previous = state.goals.get(conversation_id).cloned();
        if let Some(existing) = previous.as_ref()
            && !existing.status.is_terminal()
        {
            return Err(format!(
                "当前会话已存在未结束的目标「{}」，请先完成、停止或清除后再创建",
                existing.title
            ));
        }
        let goal = AiGoal::create(conversation_id, draft, now_ms)?;
        self.persist_goal(&goal).await?;
        state.goals.insert(conversation_id.to_owned(), goal.clone());
        state
            .run_links
            .retain(|_, link| link.conversation_id != conversation_id);
        Ok(goal)
    }

    /// 编辑目标描述与预算限制；若编辑后立即超出预算则自动停止并生成汇总。
    pub(in crate::controller) async fn update(
        &self,
        conversation_id: &str,
        draft: &AiGoalDraft,
        now_ms: u64,
    ) -> Result<GoalMutation, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        let mut goal = previous;
        goal.edit(draft, now_ms)?;
        let mut cancel_run_ids = Vec::new();
        if let Some(reason) = goal.budget_stop_reason(now_ms) {
            goal.stop(reason, now_ms);
            cancel_run_ids = run_ids_for_conversation(&state, conversation_id);
        }
        self.persist_goal(&goal).await?;
        state.goals.insert(conversation_id.to_owned(), goal.clone());
        Ok(GoalMutation {
            goal: Some(goal),
            cancel_run_ids,
        })
    }

    /// 暂停目标并返回需要取消的活动运行。
    pub(in crate::controller) async fn pause(
        &self,
        conversation_id: &str,
        now_ms: u64,
    ) -> Result<GoalMutation, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        if previous.status.is_terminal() {
            return Err("目标已结束，无法暂停".to_owned());
        }
        let mut goal = previous.clone();
        let changed = goal.pause(now_ms);
        if changed {
            self.persist_goal(&goal).await?;
            state.goals.insert(conversation_id.to_owned(), goal.clone());
        }
        let cancel_run_ids = if changed {
            run_ids_for_conversation(&state, conversation_id)
        } else {
            Vec::new()
        };
        Ok(GoalMutation {
            goal: Some(goal),
            cancel_run_ids,
        })
    }

    /// 恢复已暂停目标；活跃目标幂等返回当前快照。
    pub(in crate::controller) async fn resume(
        &self,
        conversation_id: &str,
        now_ms: u64,
    ) -> Result<GoalMutation, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        if previous.status.is_terminal() {
            return Err("目标已结束，无法恢复".to_owned());
        }
        let mut goal = previous.clone();
        if goal.resume(now_ms) {
            self.persist_goal(&goal).await?;
            state.goals.insert(conversation_id.to_owned(), goal.clone());
        }
        Ok(GoalMutation {
            goal: Some(goal),
            cancel_run_ids: Vec::new(),
        })
    }

    /// 将目标标记为完成并生成汇总，同时取消其活动运行。
    pub(in crate::controller) async fn complete(
        &self,
        conversation_id: &str,
        now_ms: u64,
    ) -> Result<GoalMutation, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        if previous.status == AiGoalStatus::Stopped {
            return Err("目标已停止，无法标记完成".to_owned());
        }
        let mut goal = previous.clone();
        if goal.complete(now_ms) {
            self.persist_goal(&goal).await?;
            state.goals.insert(conversation_id.to_owned(), goal.clone());
        }
        let cancel_run_ids = if goal.status == AiGoalStatus::Completed {
            run_ids_for_conversation(&state, conversation_id)
        } else {
            Vec::new()
        };
        Ok(GoalMutation {
            goal: Some(goal),
            cancel_run_ids,
        })
    }

    /// 用户主动停止目标并生成汇总，同时取消其活动运行。
    pub(in crate::controller) async fn stop(
        &self,
        conversation_id: &str,
        now_ms: u64,
    ) -> Result<GoalMutation, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        if previous.status == AiGoalStatus::Completed {
            return Err("目标已完成，无法停止".to_owned());
        }
        let mut goal = previous.clone();
        if goal.stop(AiGoalStopReason::UserStopped, now_ms) {
            self.persist_goal(&goal).await?;
            state.goals.insert(conversation_id.to_owned(), goal.clone());
        }
        let cancel_run_ids = run_ids_for_conversation(&state, conversation_id);
        Ok(GoalMutation {
            goal: Some(goal),
            cancel_run_ids,
        })
    }

    /// 清除会话目标；不取消当前运行，仅解除其目标归属。
    pub(in crate::controller) async fn clear(
        &self,
        conversation_id: &str,
    ) -> Result<Option<AiGoal>, String> {
        let mut state = self.inner.state.lock().await;
        if !state.goals.contains_key(conversation_id) {
            return Ok(None);
        }
        self.delete_persisted(conversation_id).await?;
        state.goals.remove(conversation_id);
        state
            .run_links
            .retain(|_, link| link.conversation_id != conversation_id);
        Ok(None)
    }

    /// 关联运维目标或任务单。
    pub(in crate::controller) async fn link_item(
        &self,
        conversation_id: &str,
        kind: AiGoalLinkKind,
        id: &str,
        title: &str,
        now_ms: u64,
    ) -> Result<AiGoal, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        let mut goal = previous;
        goal.link_item(kind, id, title, now_ms)?;
        self.persist_goal(&goal).await?;
        state.goals.insert(conversation_id.to_owned(), goal.clone());
        Ok(goal)
    }

    /// 移除关联项。
    pub(in crate::controller) async fn unlink_item(
        &self,
        conversation_id: &str,
        id: &str,
        now_ms: u64,
    ) -> Result<AiGoal, String> {
        let mut state = self.inner.state.lock().await;
        let previous = self.require_goal(&state, conversation_id)?.clone();
        let mut goal = previous;
        if goal.unlink_item(id, now_ms) {
            self.persist_goal(&goal).await?;
            state.goals.insert(conversation_id.to_owned(), goal.clone());
        }
        Ok(goal)
    }

    /// 运行开始时判定目标状态、检查并预占轮次，返回模型上下文。
    pub(in crate::controller) async fn begin_run(
        &self,
        conversation_id: &str,
        run_id: &str,
        now_ms: u64,
    ) -> BeginRunOutcome {
        let mut state = self.inner.state.lock().await;
        let Some(previous) = state.goals.get(conversation_id).cloned() else {
            return BeginRunOutcome::Unbound;
        };
        if previous.status.is_terminal() {
            return BeginRunOutcome::Unbound;
        }
        if previous.status == AiGoalStatus::Paused {
            return BeginRunOutcome::Rejected {
                message: format!(
                    "目标「{}」已暂停，请先在目标面板恢复目标后再发送消息",
                    previous.title
                ),
            };
        }
        let mut goal = previous;
        goal.refresh_elapsed(now_ms);
        if let Some(reason) = goal.budget_stop_reason(now_ms) {
            let reason_text = reason.summary_text();
            goal.stop(reason, now_ms);
            if let Err(error) = self.persist_goal(&goal).await {
                return BeginRunOutcome::Failed { message: error };
            }
            let message = format!("目标「{}」已自动停止：{reason_text}", goal.title);
            state.goals.insert(conversation_id.to_owned(), goal.clone());
            return BeginRunOutcome::Stopped {
                goal: Box::new(goal),
                message,
            };
        }
        goal.begin_turn(now_ms);
        if let Err(error) = self.persist_goal(&goal).await {
            return BeginRunOutcome::Failed { message: error };
        }
        let goal_id = goal.goal_id.clone();
        let prompt = goal.model_context(now_ms);
        state.goals.insert(conversation_id.to_owned(), goal);
        state.run_links.insert(
            run_id.to_owned(),
            GoalRunLink {
                conversation_id: conversation_id.to_owned(),
            },
        );
        BeginRunOutcome::Attributed { goal_id, prompt }
    }

    /// 运行注册失败或初始化失败时回滚已经预占的轮次与运行归属。
    pub(in crate::controller) async fn abort_run_start(
        &self,
        run_id: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        let mut state = self.inner.state.lock().await;
        let Some(link) = state.run_links.remove(run_id) else {
            return Ok(());
        };
        let Some(previous) = state.goals.get(&link.conversation_id).cloned() else {
            return Ok(());
        };
        if previous.status != AiGoalStatus::Active {
            return Ok(());
        }
        let mut goal = previous;
        goal.abort_turn(now_ms);
        self.persist_goal(&goal).await?;
        state.goals.insert(link.conversation_id, goal);
        Ok(())
    }

    /// 运行结束：结算当前轮次、检查轮次/时长上限，达到上限自动停止并生成汇总。
    #[cfg(test)]
    pub(in crate::controller) async fn finish_run(
        &self,
        run_id: &str,
        now_ms: u64,
    ) -> Result<Option<AiGoal>, String> {
        self.finish_run_with_checkpoint(run_id, now_ms, None).await
    }

    /// 运行结束并携带最近有效进展检查点，持久化到目标供下一轮续跑恢复。
    pub(in crate::controller) async fn finish_run_with_checkpoint(
        &self,
        run_id: &str,
        now_ms: u64,
        progress: Option<(String, Option<String>)>,
    ) -> Result<Option<AiGoal>, String> {
        let mut state = self.inner.state.lock().await;
        let Some(link) = state.run_links.remove(run_id) else {
            return Ok(None);
        };
        let Some(previous) = state.goals.get(&link.conversation_id).cloned() else {
            return Ok(None);
        };
        if previous.status.is_terminal() {
            return Ok(None);
        }
        let mut goal = previous;
        goal.refresh_elapsed(now_ms);
        if let Some((summary, entry_id)) = progress {
            goal.update_progress(&summary, entry_id, now_ms);
        }
        if goal.status == AiGoalStatus::Active
            && let Some(reason) = budget_reason_for_goal(
                &goal,
                now_ms,
                !has_active_runs(&state, &link.conversation_id),
            )
        {
            goal.stop(reason, now_ms);
        }
        goal.updated_at_ms = now_ms;
        goal.revision = goal.revision.saturating_add(1);
        self.persist_goal(&goal).await?;
        state.goals.insert(link.conversation_id, goal.clone());
        Ok(Some(goal))
    }

    /// 记录一次已结束的工具调用到所属运行对应的目标。
    pub(in crate::controller) async fn record_tool_call_for_run(&self, run_id: &str, now_ms: u64) {
        let mut state = self.inner.state.lock().await;
        if let Some(goal) = goal_for_run_mut(&mut state, run_id)
            && goal.status == AiGoalStatus::Active
        {
            goal.record_tool_call(now_ms);
        }
    }

    /// 记录一次审批请求到所属运行对应的目标。
    pub(in crate::controller) async fn record_approval_for_run(&self, run_id: &str, now_ms: u64) {
        let mut state = self.inner.state.lock().await;
        if let Some(goal) = goal_for_run_mut(&mut state, run_id)
            && goal.status == AiGoalStatus::Active
        {
            goal.record_approval(now_ms);
        }
    }

    /// 记录一次子任务派发到所属运行对应的目标。
    pub(in crate::controller) async fn record_subtask_for_run(&self, run_id: &str, now_ms: u64) {
        let mut state = self.inner.state.lock().await;
        if let Some(goal) = goal_for_run_mut(&mut state, run_id)
            && goal.status == AiGoalStatus::Active
        {
            goal.record_subtask(now_ms);
        }
    }

    /// 检查并自动停止所有达到预算上限的活跃目标，返回停止结果与需取消运行。
    pub(in crate::controller) async fn expire_due_goals(
        &self,
        now_ms: u64,
    ) -> Result<ExpiredGoals, String> {
        let mut state = self.inner.state.lock().await;
        let due: Vec<(String, AiGoalStopReason)> = state
            .goals
            .iter()
            .filter(|(_, goal)| goal.status == AiGoalStatus::Active)
            .filter_map(|(conversation_id, goal)| {
                budget_reason_for_goal(goal, now_ms, !has_active_runs(&state, conversation_id))
                    .map(|reason| (conversation_id.clone(), reason))
            })
            .collect();
        let mut stopped = Vec::with_capacity(due.len());
        let mut cancel_run_ids = Vec::new();
        for (conversation_id, reason) in due {
            let Some(previous) = state.goals.get(&conversation_id).cloned() else {
                continue;
            };
            let mut goal = previous;
            goal.stop(reason, now_ms);
            self.persist_goal(&goal).await?;
            cancel_run_ids.extend(run_ids_for_conversation(&state, &conversation_id));
            state.goals.insert(conversation_id, goal.clone());
            stopped.push(goal);
        }
        Ok(ExpiredGoals {
            goals: stopped,
            cancel_run_ids,
        })
    }

    fn require_goal<'a>(
        &self,
        state: &'a GoalState,
        conversation_id: &str,
    ) -> Result<&'a AiGoal, String> {
        state
            .goals
            .get(conversation_id)
            .ok_or_else(|| "当前会话尚未绑定长期目标".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{AiGoalService, BeginRunOutcome};
    use std::sync::Arc;
    use transom_core::{AiGoalDraft, AiGoalStatus, AiGoalStopReason, AiGoalTimelineKind};
    use transom_store::AiStore;

    fn draft(max_turns: Option<u32>, max_duration_secs: Option<u64>) -> AiGoalDraft {
        AiGoalDraft {
            title: "恢复服务".to_owned(),
            expected_outcome: "健康检查通过".to_owned(),
            constraints: "仅本机操作".to_owned(),
            acceptance_criteria: "接口返回 200".to_owned(),
            max_turns,
            max_duration_secs,
        }
    }

    #[tokio::test]
    async fn run_lifecycle_counts_tools_and_stops_at_turn_limit() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = Arc::new(AiStore::with_root(dir.path().to_path_buf()));
        let service = AiGoalService::load(store).await;
        let created = service
            .create("conv-1", &draft(Some(2), Some(600)), 1_000)
            .await
            .expect("应创建目标");
        assert_eq!(created.status, AiGoalStatus::Active);

        let first = service.begin_run("conv-1", "run-1", 2_000).await;
        let BeginRunOutcome::Attributed { prompt, .. } = first else {
            panic!("第一轮应归属目标");
        };
        assert!(prompt.expect("应提供上下文").contains("恢复服务"));
        service.record_tool_call_for_run("run-1", 2_100).await;
        let after_first = service
            .finish_run("run-1", 3_000)
            .await
            .expect("结算应成功")
            .expect("目标应存在");
        assert_eq!(after_first.turns_used, 1);
        assert_eq!(after_first.tool_calls, 1);
        assert_eq!(after_first.status, AiGoalStatus::Active);

        let second = service.begin_run("conv-1", "run-2", 4_000).await;
        assert!(matches!(second, BeginRunOutcome::Attributed { .. }));
        let after_second = service
            .finish_run("run-2", 5_000)
            .await
            .expect("结算应成功")
            .expect("目标应存在");
        assert_eq!(after_second.status, AiGoalStatus::Stopped);
        assert_eq!(
            after_second.stop_reason,
            Some(AiGoalStopReason::MaxTurns { limit: 2 })
        );
        let summary = after_second.summary.as_ref().expect("停止应生成汇总");
        assert!(summary.text.contains("最大轮次上限"));
        assert_eq!(
            after_second.timeline.last().map(|event| event.kind),
            Some(AiGoalTimelineKind::Stopped)
        );

        let rejected = service.begin_run("conv-1", "run-3", 6_000).await;
        assert!(matches!(rejected, BeginRunOutcome::Unbound));
    }

    #[tokio::test]
    async fn pause_freezes_elapsed_time_and_cancels_active_run() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = Arc::new(AiStore::with_root(dir.path().to_path_buf()));
        let service = AiGoalService::load(store).await;
        service
            .create("conv-1", &draft(None, None), 1_000)
            .await
            .expect("应创建目标");
        assert!(matches!(
            service.begin_run("conv-1", "run-1", 2_000).await,
            BeginRunOutcome::Attributed { .. }
        ));
        let paused = service.pause("conv-1", 4_000).await.expect("暂停应成功");
        assert_eq!(paused.cancel_run_ids, vec!["run-1".to_owned()]);
        let goal = paused.goal.expect("应返回暂停快照");
        assert_eq!(goal.status, AiGoalStatus::Paused);
        assert_eq!(goal.elapsed_ms(100_000), 3_000);
        let rejected = service.begin_run("conv-1", "run-2", 5_000).await;
        assert!(matches!(rejected, BeginRunOutcome::Rejected { .. }));
        let resumed = service.resume("conv-1", 100_000).await.expect("恢复应成功");
        let goal = resumed.goal.expect("应返回恢复快照");
        assert_eq!(goal.elapsed_ms(105_000), 8_000);
    }

    #[tokio::test]
    async fn duration_expiry_stops_goal_and_returns_active_runs() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = Arc::new(AiStore::with_root(dir.path().to_path_buf()));
        let service = AiGoalService::load(store).await;
        service
            .create("conv-1", &draft(None, Some(1)), 0)
            .await
            .expect("应创建目标");
        assert!(matches!(
            service.begin_run("conv-1", "run-1", 100).await,
            BeginRunOutcome::Attributed { .. }
        ));
        let expired = service
            .expire_due_goals(1_500)
            .await
            .expect("应检查到期目标");
        assert_eq!(expired.cancel_run_ids, vec!["run-1".to_owned()]);
        assert_eq!(expired.goals.len(), 1);
        let goal = &expired.goals[0];
        assert_eq!(goal.status, AiGoalStatus::Stopped);
        assert_eq!(
            goal.stop_reason,
            Some(AiGoalStopReason::MaxDuration { limit_secs: 1 })
        );
        assert!(goal.summary.is_some());
    }

    #[tokio::test]
    async fn links_are_persisted_and_removable() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = Arc::new(AiStore::with_root(dir.path().to_path_buf()));
        let service = AiGoalService::load(store).await;
        service
            .create("conv-1", &draft(None, None), 0)
            .await
            .expect("应创建目标");
        let linked = service
            .link_item(
                "conv-1",
                transom_core::AiGoalLinkKind::TaskTicket,
                "OPS-42",
                "恢复支付",
                10,
            )
            .await
            .expect("关联应成功");
        assert_eq!(linked.links.len(), 1);
        let cleared = service
            .unlink_item("conv-1", "OPS-42", 20)
            .await
            .expect("解除关联应成功");
        assert!(cleared.links.is_empty());
        service.clear("conv-1").await.expect("清除应成功");
        assert!(service.snapshot().await.0.is_empty());
    }
    #[tokio::test]
    async fn progress_checkpoint_is_persisted_and_injected_into_next_turn() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = Arc::new(AiStore::with_root(dir.path().to_path_buf()));
        let service = AiGoalService::load(store).await;
        service
            .create("conv-progress", &draft(None, None), 1_000)
            .await
            .expect("目标创建失败");
        assert!(matches!(
            service.begin_run("conv-progress", "run-1", 2_000).await,
            BeginRunOutcome::Attributed { .. }
        ));
        let finished = service
            .finish_run_with_checkpoint(
                "run-1",
                3_000,
                Some((
                    "已完成 Nginx 配置检查，下一步重启服务".to_owned(),
                    Some("entry-assistant-1".to_owned()),
                )),
            )
            .await
            .expect("结算失败")
            .expect("目标应存在");
        let progress = finished.progress.expect("应持久化进度检查点");
        assert!(progress.summary.contains("Nginx"));
        assert_eq!(progress.last_entry_id.as_deref(), Some("entry-assistant-1"));
        match service.begin_run("conv-progress", "run-2", 4_000).await {
            BeginRunOutcome::Attributed { prompt, .. } => {
                let prompt = prompt.expect("应提供目标上下文");
                assert!(prompt.contains("上一轮进度检查点"));
                assert!(prompt.contains("已完成 Nginx 配置检查"));
            }
            _ => panic!("第二轮应归属目标"),
        }
    }
}
