//! 会话长期目标（Goal）的纯状态迁移、预算判断、汇总生成与关联项管理。

use uuid::Uuid;

use super::ai_goal::{
    AiGoal, AiGoalDraft, AiGoalLink, AiGoalLinkKind, AiGoalProgress, AiGoalStatus,
    AiGoalStopReason, AiGoalSummary, AiGoalTimelineEvent, AiGoalTimelineKind, MAX_GOAL_LINKS,
    MAX_GOAL_TIMELINE_EVENTS,
};

impl AiGoal {
    /// 创建新目标，初始状态为活跃并开始累计活跃时长。
    ///
    /// # Errors
    /// 草稿未通过校验时返回中文校验错误。
    pub fn create(conversation_id: &str, draft: &AiGoalDraft, now_ms: u64) -> Result<Self, String> {
        let draft = draft.normalized()?;
        let mut goal = Self {
            goal_id: format!("goal-{}", Uuid::new_v4().simple()),
            conversation_id: conversation_id.to_owned(),
            title: draft.title,
            expected_outcome: draft.expected_outcome,
            constraints: draft.constraints,
            acceptance_criteria: draft.acceptance_criteria,
            status: AiGoalStatus::Active,
            stop_reason: None,
            max_turns: draft.max_turns,
            max_duration_secs: draft.max_duration_secs,
            turns_used: 0,
            tool_calls: 0,
            approvals: 0,
            subtasks: 0,
            executed_ms: 0,
            active_since_ms: Some(now_ms),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            finished_at_ms: None,
            revision: 1,
            timeline: Vec::with_capacity(8),
            links: Vec::new(),
            progress: None,
            summary: None,
        };
        goal.push_timeline(AiGoalTimelineKind::Started, now_ms, None);
        Ok(goal)
    }

    /// 返回目标当前累计执行时长（暂停/终态时不再增长）。
    pub fn elapsed_ms(&self, now_ms: u64) -> u64 {
        let running = self
            .active_since_ms
            .filter(|_| self.status == AiGoalStatus::Active)
            .map(|since| now_ms.saturating_sub(since))
            .unwrap_or(0);
        self.executed_ms.saturating_add(running)
    }

    /// 将当前活跃区间计入累计时长并刷新更新时间。
    pub fn refresh_elapsed(&mut self, now_ms: u64) {
        if self.status == AiGoalStatus::Active {
            let since = self.active_since_ms.unwrap_or(now_ms);
            self.executed_ms = self
                .executed_ms
                .saturating_add(now_ms.saturating_sub(since));
            self.active_since_ms = Some(now_ms);
        } else {
            self.active_since_ms = None;
        }
        self.updated_at_ms = now_ms;
    }

    /// 判断目标是否已达到轮次或时长预算上限。
    pub fn budget_stop_reason(&self, now_ms: u64) -> Option<AiGoalStopReason> {
        if let Some(limit) = self.max_turns
            && limit > 0
            && self.turns_used >= limit
        {
            return Some(AiGoalStopReason::MaxTurns { limit });
        }
        if let Some(limit_secs) = self.max_duration_secs
            && limit_secs > 0
            && self.elapsed_ms(now_ms) >= limit_secs.saturating_mul(1000)
        {
            return Some(AiGoalStopReason::MaxDuration { limit_secs });
        }
        None
    }

    /// 暂停活跃目标；暂停期间冻结活跃时长。
    pub fn pause(&mut self, now_ms: u64) -> bool {
        if self.status != AiGoalStatus::Active {
            return false;
        }
        self.refresh_elapsed(now_ms);
        self.status = AiGoalStatus::Paused;
        self.active_since_ms = None;
        self.revision = self.revision.saturating_add(1);
        self.push_timeline(AiGoalTimelineKind::Paused, now_ms, None);
        self.updated_at_ms = now_ms;
        true
    }

    /// 恢复已暂停目标，重新开始累计活跃时长。
    pub fn resume(&mut self, now_ms: u64) -> bool {
        if self.status != AiGoalStatus::Paused {
            return false;
        }
        self.status = AiGoalStatus::Active;
        self.active_since_ms = Some(now_ms);
        self.revision = self.revision.saturating_add(1);
        self.push_timeline(
            AiGoalTimelineKind::Active,
            now_ms,
            Some("目标已恢复执行".to_owned()),
        );
        self.updated_at_ms = now_ms;
        true
    }

    /// 编辑目标描述与预算限制；终态目标不可编辑。
    ///
    /// # Errors
    /// 目标已结束或草稿非法时返回中文错误。
    pub fn edit(&mut self, draft: &AiGoalDraft, now_ms: u64) -> Result<(), String> {
        if self.status.is_terminal() {
            return Err("目标已结束，无法编辑".to_owned());
        }
        let draft = draft.normalized()?;
        self.refresh_elapsed(now_ms);
        self.title = draft.title;
        self.expected_outcome = draft.expected_outcome;
        self.constraints = draft.constraints;
        self.acceptance_criteria = draft.acceptance_criteria;
        self.max_turns = draft.max_turns;
        self.max_duration_secs = draft.max_duration_secs;
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms;
        Ok(())
    }

    /// 将目标标记为完成并生成汇总。
    pub fn complete(&mut self, now_ms: u64) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.refresh_elapsed(now_ms);
        self.status = AiGoalStatus::Completed;
        self.stop_reason = None;
        self.active_since_ms = None;
        self.finished_at_ms = Some(now_ms);
        self.revision = self.revision.saturating_add(1);
        self.push_timeline(AiGoalTimelineKind::Completed, now_ms, None);
        self.updated_at_ms = now_ms;
        self.summary = Some(self.build_summary(now_ms));
        true
    }

    /// 停止目标（用户主动或预算上限触发）并生成汇总。
    pub fn stop(&mut self, reason: AiGoalStopReason, now_ms: u64) -> bool {
        if self.status.is_terminal() {
            return false;
        }
        self.refresh_elapsed(now_ms);
        self.status = AiGoalStatus::Stopped;
        self.active_since_ms = None;
        self.finished_at_ms = Some(now_ms);
        self.revision = self.revision.saturating_add(1);
        self.push_timeline(
            AiGoalTimelineKind::Stopped,
            now_ms,
            Some(reason.summary_text()),
        );
        self.stop_reason = Some(reason);
        self.updated_at_ms = now_ms;
        self.summary = Some(self.build_summary(now_ms));
        true
    }

    /// 记录一轮目标执行开始，并写入进行中状态事件。
    pub fn begin_turn(&mut self, now_ms: u64) {
        if self.status != AiGoalStatus::Active {
            return;
        }
        self.turns_used = self.turns_used.saturating_add(1);
        self.refresh_elapsed(now_ms);
        let detail = format!("第 {} 轮开始执行", self.turns_used);
        self.push_timeline(AiGoalTimelineKind::Active, now_ms, Some(detail));
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 启动失败时回滚已经预占的轮次。
    pub fn abort_turn(&mut self, now_ms: u64) {
        self.turns_used = self.turns_used.saturating_sub(1);
        self.refresh_elapsed(now_ms);
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 统计一次已结束的工具调用。
    pub fn record_tool_call(&mut self, now_ms: u64) {
        self.tool_calls = self.tool_calls.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 统计一次审批请求。
    pub fn record_approval(&mut self, now_ms: u64) {
        self.approvals = self.approvals.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 统计一次子任务派发。
    pub fn record_subtask(&mut self, now_ms: u64) {
        self.subtasks = self.subtasks.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 关联一个运维目标或任务单；重复 ID 时更新标题。
    ///
    /// # Errors
    /// 目标已结束、引用为空或超过关联上限时返回中文错误。
    pub fn link_item(
        &mut self,
        kind: AiGoalLinkKind,
        id: &str,
        title: &str,
        now_ms: u64,
    ) -> Result<(), String> {
        if self.status.is_terminal() {
            return Err("目标已结束，无法关联新的运维目标或任务单".to_owned());
        }
        let id = id.trim();
        let title = title.trim();
        if id.is_empty() {
            return Err("关联项标识不能为空".to_owned());
        }
        let display = if title.is_empty() { id } else { title };
        if let Some(existing) = self
            .links
            .iter_mut()
            .find(|link| link.kind == kind && link.id == id)
        {
            existing.title = display.to_owned();
        } else {
            if self.links.len() >= MAX_GOAL_LINKS {
                return Err(format!("目标最多关联 {MAX_GOAL_LINKS} 个运维目标或任务单"));
            }
            self.links.push(AiGoalLink {
                kind,
                id: id.to_owned(),
                title: display.to_owned(),
                added_at_ms: now_ms,
            });
        }
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms;
        Ok(())
    }

    /// 移除指定关联项；不存在时返回 false。
    pub fn unlink_item(&mut self, id: &str, now_ms: u64) -> bool {
        let before = self.links.len();
        self.links.retain(|link| link.id != id);
        let removed = self.links.len() != before;
        if removed {
            self.revision = self.revision.saturating_add(1);
            self.updated_at_ms = now_ms;
        }
        removed
    }

    /// 记录最近一轮的进度检查点，供后续轮次与重启后恢复任务上下文。
    pub fn update_progress(&mut self, summary: &str, last_entry_id: Option<String>, now_ms: u64) {
        let trimmed = summary.trim();
        if trimmed.is_empty() || self.status.is_terminal() {
            return;
        }
        let clipped: String = trimmed.chars().take(2000).collect();
        self.progress = Some(AiGoalProgress {
            summary: clipped,
            last_entry_id,
            updated_at_ms: now_ms,
        });
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = now_ms;
    }

    /// 构造注入模型系统提示词的目标上下文段落；终态目标不再注入。
    pub fn model_context(&self, now_ms: u64) -> Option<String> {
        if self.status.is_terminal() {
            return None;
        }
        let mut lines = Vec::with_capacity(10);
        lines.push(format!("## 当前会话长期目标\n- 标题：{}", self.title));
        if !self.expected_outcome.is_empty() {
            lines.push(format!("- 期望结果：{}", self.expected_outcome));
        }
        if !self.constraints.is_empty() {
            lines.push(format!("- 约束边界：{}", self.constraints));
        }
        if !self.acceptance_criteria.is_empty() {
            lines.push(format!("- 验收标准：{}", self.acceptance_criteria));
        }
        let turn_limit = self
            .max_turns
            .map(|limit| format!("{}/{}", self.turns_used, limit))
            .unwrap_or_else(|| format!("{}/不限", self.turns_used));
        let duration_limit = self
            .max_duration_secs
            .map(|limit| format!("{}/{} 秒", self.elapsed_ms(now_ms) / 1000, limit))
            .unwrap_or_else(|| format!("{} 秒/不限", self.elapsed_ms(now_ms) / 1000));
        lines.push(format!(
            "- 当前进度：轮次 {turn_limit}，活跃时长 {duration_limit}"
        ));
        if let Some(progress) = &self.progress
            && !progress.summary.trim().is_empty()
        {
            lines.push(format!("- 上一轮进度检查点：{}", progress.summary));
        }
        if !self.links.is_empty() {
            let links = self
                .links
                .iter()
                .map(|link| format!("{}（{}）", link.title, link.id))
                .collect::<Vec<_>>()
                .join("、");
            lines.push(format!("- 已关联运维目标/任务单：{links}"));
        }
        lines.push(
            "请围绕该目标推进，严格遵守约束边界并对照验收标准验证结果；若用户请求偏离目标，先指出差异并询问是否调整目标。"
                .to_owned(),
        );
        Some(lines.join("\n"))
    }

    fn build_summary(&self, now_ms: u64) -> AiGoalSummary {
        let duration_ms = self.elapsed_ms(now_ms);
        let status_text = match self.status {
            AiGoalStatus::Completed => "已完成",
            AiGoalStatus::Stopped => "已停止",
            AiGoalStatus::Active => "进行中",
            AiGoalStatus::Paused => "已暂停",
        };
        let reason_text = self
            .stop_reason
            .as_ref()
            .map(|reason| format!("，停止原因：{}", reason.summary_text()))
            .unwrap_or_default();
        let link_text = if self.links.is_empty() {
            String::new()
        } else {
            format!("，关联运维目标/任务单 {} 项", self.links.len())
        };
        let seconds = duration_ms / 1000;
        let text = format!(
            "目标「{}」{status_text}{reason_text}。共执行 {} 轮，调用工具 {} 次，处理审批 {} 次，派发子任务 {} 个，活跃执行时长 {seconds} 秒{link_text}。",
            self.title, self.turns_used, self.tool_calls, self.approvals, self.subtasks
        );
        AiGoalSummary {
            text,
            duration_ms,
            turns_used: self.turns_used,
            tool_calls: self.tool_calls,
            approvals: self.approvals,
            subtasks: self.subtasks,
            link_count: self.links.len().min(u32::MAX as usize) as u32,
            finished_at_ms: now_ms,
        }
    }

    fn push_timeline(&mut self, kind: AiGoalTimelineKind, at_ms: u64, detail: Option<String>) {
        self.timeline.push(AiGoalTimelineEvent {
            kind,
            at_ms,
            detail,
        });
        if self.timeline.len() > MAX_GOAL_TIMELINE_EVENTS {
            let overflow = self.timeline.len() - MAX_GOAL_TIMELINE_EVENTS;
            self.timeline.drain(..overflow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AiGoal, AiGoalDraft, AiGoalLinkKind, AiGoalStatus, AiGoalStopReason, AiGoalTimelineKind,
    };

    fn draft() -> AiGoalDraft {
        AiGoalDraft {
            title: " 修复支付服务 ".to_owned(),
            expected_outcome: "接口恢复 200".to_owned(),
            constraints: "仅变更本机".to_owned(),
            acceptance_criteria: "巡检全绿".to_owned(),
            max_turns: Some(2),
            max_duration_secs: Some(60),
        }
    }

    #[test]
    fn pause_excludes_time_from_active_duration() {
        let mut goal = AiGoal::create("conv-1", &draft(), 1_000).expect("目标创建应成功");
        assert_eq!(goal.elapsed_ms(6_000), 5_000);
        assert!(goal.pause(6_000));
        assert_eq!(goal.status, AiGoalStatus::Paused);
        assert_eq!(goal.elapsed_ms(60_000), 5_000);
        assert!(goal.resume(100_000));
        assert_eq!(goal.elapsed_ms(103_000), 8_000);
    }

    #[test]
    fn budget_limits_stop_goal_with_reason_and_summary() {
        let mut goal = AiGoal::create("conv-1", &draft(), 0).expect("目标创建应成功");
        goal.begin_turn(0);
        goal.begin_turn(1);
        assert_eq!(
            goal.budget_stop_reason(2),
            Some(AiGoalStopReason::MaxTurns { limit: 2 })
        );
        goal.record_tool_call(2);
        goal.record_approval(2);
        goal.record_subtask(2);
        assert!(goal.stop(AiGoalStopReason::MaxTurns { limit: 2 }, 2));
        let summary = goal.summary.as_ref().expect("停止时必须生成汇总");
        assert!(summary.text.contains("最大轮次上限"));
        assert!(summary.text.contains("调用工具 1 次"));
        assert_eq!(
            goal.timeline.last().map(|e| e.kind),
            Some(AiGoalTimelineKind::Stopped)
        );
    }

    #[test]
    fn edits_links_and_validation_follow_goal_state() {
        let mut goal = AiGoal::create("conv-1", &draft(), 0).expect("目标创建应成功");
        assert!(
            goal.link_item(AiGoalLinkKind::TaskTicket, "OPS-1", "工单", 1)
                .is_ok()
        );
        assert_eq!(goal.links.len(), 1);
        assert!(goal.unlink_item("OPS-1", 2));
        assert!(goal.links.is_empty());
        let mut invalid = draft();
        invalid.title = "   ".to_owned();
        assert!(goal.edit(&invalid, 3).is_err());
        let mut updated = draft();
        updated.title = "新标题".to_owned();
        updated.max_turns = None;
        assert!(goal.edit(&updated, 4).is_ok());
        assert_eq!(goal.title, "新标题");
        assert!(goal.complete(5));
        assert!(goal.summary.is_some());
        assert!(goal.edit(&updated, 6).is_err());
        assert!(goal.model_context(6).is_none());
    }

    #[test]
    fn context_prompt_contains_goal_fields_and_link() {
        let mut goal = AiGoal::create("conv-1", &draft(), 0).expect("目标创建应成功");
        goal.link_item(AiGoalLinkKind::OperationGoal, "OP-9", "容量巡检", 1)
            .expect("关联应成功");
        let context = goal.model_context(2).expect("活跃目标应提供上下文");
        assert!(context.contains("修复支付服务"));
        assert!(context.contains("约束边界：仅变更本机"));
        assert!(context.contains("容量巡检"));
    }
}
