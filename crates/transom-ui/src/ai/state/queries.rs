//! AI 面板状态纯查询辅助：目标查询、作用域解析与活动会话同步。

use transom_ai_contracts::SessionScope;
use transom_core::{AiContextBreakdownDto, AiGoal};

use super::{ActiveAiSessionKind, AiConversationUiState, AiPanelState, AiTargetMode};

impl AiConversationUiState {
    /// 根据当前选择模式、活动标签页与已连接会话列表，解析并同步有效主目标会话。
    ///
    /// 返回 `true` 表示最终生效的 `active_session` 发生了变化（需要刷新主机记忆）。
    pub(crate) fn sync_resolved_session(&mut self) -> bool {
        if let Some(pending_sid) = self.pending_pin_session_id
            && let Some(found) = self
                .connected_sessions
                .iter()
                .find(|s| s.session_id == pending_sid)
        {
            self.target_mode = AiTargetMode::PinnedTab(found.tab_id);
            self.pending_pin_session_id = None;
        }
        if let AiTargetMode::PinnedTab(tid) = self.target_mode
            && !self.connected_sessions.iter().any(|s| s.tab_id == tid)
        {
            self.target_mode = AiTargetMode::FollowActiveTab;
        }
        let next_active = match self.target_mode {
            AiTargetMode::FollowActiveTab => self.workspace_active_session.clone(),
            AiTargetMode::GlobalOnly => None,
            AiTargetMode::PinnedTab(tid) => self
                .connected_sessions
                .iter()
                .find(|s| s.tab_id == tid)
                .cloned(),
        };
        let primary_tab = next_active.as_ref().map(|s| s.tab_id);
        let primary_sid = next_active.as_ref().map(|s| s.session_id);
        self.extra_scope_tabs.retain(|tid| {
            Some(*tid) != primary_tab && self.connected_sessions.iter().any(|s| s.tab_id == *tid)
        });
        // 若已保存会话已在终端中打开，从静默协同集合移除，避免重复；未打开的继续保留
        self.extra_scope_sessions.retain(|sid| {
            Some(*sid) != primary_sid
                && !self.connected_sessions.iter().any(|s| s.session_id == *sid)
        });
        if self.active_session == next_active {
            return false;
        }
        self.active_session = next_active;
        true
    }
}

impl AiPanelState {
    /// 应用手动压缩完成事件：同步压缩后上下文统计快照与阶段提示。
    pub(crate) fn apply_context_compacted(
        &mut self,
        summary: String,
        context_breakdown: Option<AiContextBreakdownDto>,
    ) {
        if let Some(breakdown) = context_breakdown {
            self.conversation.metrics.apply_context_breakdown(breakdown);
        }
        self.run.active_stage = Some(transom_core::AiRunStage::Notice { text: summary });
    }

    /// 返回当前对话绑定的长期目标（若存在）。
    pub(crate) fn active_goal(&self) -> Option<&AiGoal> {
        let conversation_id = self.conversation.active_conversation_id.as_deref()?;
        self.conversation.goals.get(conversation_id)
    }

    /// 返回指定对话绑定的长期目标（若存在）。
    pub(crate) fn goal_for_conversation(&self, conversation_id: &str) -> Option<&AiGoal> {
        self.conversation.goals.get(conversation_id)
    }

    /// 当前对话的作用域。
    pub(crate) fn current_scope(&self) -> SessionScope {
        match &self.conversation.active_session {
            Some(session) => match session.kind {
                ActiveAiSessionKind::Ssh => SessionScope::Host(session.session_id.to_string()),
                ActiveAiSessionKind::Local => SessionScope::Local,
            },
            None => SessionScope::Global,
        }
    }

    /// 当前选中的模型显示名称。
    pub(crate) fn active_model_name(&self) -> Option<String> {
        self.config
            .settings
            .resolve_model(&self.config.selected_model_id)
            .map(|(_, m)| m.name.clone())
    }
}
