//! AI 助手面板的本地状态模型。
pub(crate) use super::mention_menu::{AiMentionCandidate, AiMentionKind};
pub(crate) use super::state_types::{
    ActiveAiRun, ActiveAiSessionInfo, ActiveAiSessionKind, AiActivePopup, AiConfigSection,
    AiDrawerTab, AiTargetMode, AiViewUiState, ConversationBranchInfo, UiChatImage, UiChatItem,
    UserMessageDelivery,
};
pub(in crate::app::ai) use stream::MessageStreamModel;
pub(crate) use transom_ai_contracts::ConversationViewState;
use transom_ai_contracts::{AiSettings, MemorySnapshot};
use transom_core::AiAppEvent;
/// 一次 AI 事件处理产生、需要视图层继续同步控件的结果。
#[derive(Default)]
pub(crate) struct AiEventOutcome {
    /// 收到有效配置快照时返回，供表单与技能列表按同一份设置重建。
    pub(crate) settings_snapshot: Option<AiSettings>,
}

/// AI 助手面板状态组合根。
#[derive(Default)]
pub(crate) struct AiPanelState {
    pub(crate) config: AiConfigUiState,
    pub(crate) conversation: AiConversationUiState,
    pub(crate) run: AiRunUiState,
    pub(crate) composer: AiComposerUiState,
    pub(crate) view: AiViewUiState,
    pub(crate) memory: MemorySnapshot,
}

mod structs;
pub(crate) use structs::{AiComposerUiState, AiConfigUiState, AiConversationUiState, AiRunUiState};

#[cfg(test)]
mod acp_probe_tests;
#[cfg(test)]
mod goal_tests;
mod history;
mod navigation;
#[cfg(test)]
mod pause_tests;
mod queries;
mod run;
mod settings;
#[cfg(test)]
mod settings_tests;
pub(in crate::app::ai) mod stream;
#[cfg(test)]
#[path = "tests/target_scope.rs"]
mod target_scope_tests;
#[cfg(test)]
mod tests;

impl AiPanelState {
    /// 消费来自控制平面的流式事件并更新会话元状态与运行态。
    pub(crate) fn apply_app_event(&mut self, event: AiAppEvent) -> AiEventOutcome {
        if !self.accepts_event(&event) {
            return AiEventOutcome::default();
        }
        let mut outcome = AiEventOutcome::default();
        match event {
            AiAppEvent::RunStarted {
                run_id,
                conversation_id,
                title,
                ..
            } => {
                if !self.run_is_active(&run_id) {
                    self.begin_run(run_id.clone(), Some(conversation_id.clone()));
                } else {
                    self.bind_run(&run_id, &conversation_id);
                }
                if let Some(run) = self.run_by_id_mut(&run_id) {
                    run.pending_delivery = None;
                }
                self.run.background_run_errors.remove(&conversation_id);
                self.run.background_run_paused.remove(&conversation_id);
                self.run.background_run_cancelled.remove(&conversation_id);
                let visible = self.run_by_id(&run_id).is_some_and(|run| !run.detached)
                    && self
                        .conversation
                        .active_conversation_id
                        .as_deref()
                        .is_none_or(|cid| cid == conversation_id);
                if visible {
                    self.conversation.active_conversation_id = Some(conversation_id);
                    if !title.trim().is_empty() {
                        self.conversation.active_conversation_title = Some(title);
                    }
                    self.view.status_error = None;
                    self.view.status_paused = false;
                    self.view.status_cancelled = false;
                    self.run.active_plan = None;
                    self.run.active_stage = Some(transom_core::AiRunStage::PreparingContext);
                    self.view.status_panel_expanded = true;
                    self.run.tasks_drawer_expanded = false;
                    self.conversation.metrics.turns =
                        self.conversation.metrics.turns.saturating_add(1);
                }
            }
            AiAppEvent::ReasoningDelta { .. } | AiAppEvent::TextDelta { .. } => {}
            AiAppEvent::TurnEnd {
                conversation_id,
                tokens_per_sec,
                metrics,
                ..
            } => {
                if self.conversation_is_current(&conversation_id) {
                    self.conversation
                        .metrics
                        .record_turn(tokens_per_sec, &metrics);
                }
            }
            AiAppEvent::ToolCard(dto) => {
                if !dto.running && self.conversation_is_current(&dto.conversation_id) {
                    self.conversation.metrics.steps =
                        self.conversation.metrics.steps.saturating_add(1);
                    self.conversation.metrics.tool_duration_ms = self
                        .conversation
                        .metrics
                        .tool_duration_ms
                        .saturating_add(dto.duration_ms);
                }
            }
            AiAppEvent::ApprovalRequested(dto) => {
                self.run.pending_approvals.push(dto);
            }
            AiAppEvent::RunFinished {
                run_id,
                conversation_id,
                error,
                cancelled,
                paused,
                ..
            } => {
                let terminal =
                    transom_core::AiRunState::terminal_for(error.as_deref(), cancelled, paused);
                if let Some(run) = self.run_by_id_mut(&run_id)
                    && let Err(err) = run.state.transition(terminal)
                {
                    log::warn!("记录 UI AI 运行终态失败（run_id: {run_id}）: {err}");
                }
                let visible = self.current_run_id() == Some(run_id.as_str())
                    || self.conversation_is_current(&conversation_id);
                self.finish_run(&run_id);
                self.run.background_streams.remove(&run_id);
                self.run.pending_approvals.retain(|approval| {
                    approval.run_id != run_id && approval.owner_run_id != run_id
                });
                if self
                    .run
                    .handoff_pending
                    .as_ref()
                    .is_some_and(|(pending_run_id, _, _)| pending_run_id == &run_id)
                {
                    self.run.handoff_pending = None;
                }
                if visible {
                    self.run.active_stage = None;
                    if let Some(plan) = &mut self.run.active_plan {
                        plan.focus = None;
                    }
                    self.view.status_panel_expanded = false;
                    if let Some(err) = error {
                        self.view.status_error = Some(err);
                    }
                    self.view.status_paused = paused;
                    self.view.status_cancelled = cancelled;
                } else {
                    if cancelled {
                        self.run
                            .background_run_cancelled
                            .insert(conversation_id.clone());
                    }
                    if let Some(err) = error {
                        if paused {
                            self.run
                                .background_run_paused
                                .insert(conversation_id.clone());
                        }
                        self.run.background_run_errors.insert(conversation_id, err);
                    }
                }
            }
            AiAppEvent::TerminalContextRequested { .. } | AiAppEvent::AppActionRequested { .. } => {
            }
            AiAppEvent::SettingsSaved {
                request_id,
                revision: _,
                error,
            } => self.handle_settings_saved(request_id, error),
            AiAppEvent::SettingsSnapshot {
                request_id,
                settings_json,
                revision: _,
                error,
            } => {
                outcome.settings_snapshot =
                    self.handle_settings_snapshot(request_id, settings_json, error);
            }
            AiAppEvent::ModelsDiscovered { models, error, .. } => {
                if let Some(err) = error {
                    self.config.discovery_status = Some(err);
                } else {
                    self.config.discovered_models = models;
                    self.config.discovery_status = Some(format!(
                        "{} {}",
                        rust_i18n::t!("ai.discovered_models"),
                        self.config.discovered_models.len()
                    ));
                }
            }
            AiAppEvent::ConnectionTested { detail, .. } => {
                self.config.discovery_status = Some(detail);
            }
            AiAppEvent::PlanUpdated {
                run_id,
                conversation_id,
                plan,
            } => {
                if self.run_event_is_visible(&run_id, &conversation_id) {
                    if let Some(f) = &plan.focus {
                        self.run.active_stage =
                            Some(transom_core::AiRunStage::Notice { text: f.clone() });
                    }
                    self.run.active_plan = Some(plan);
                } else if let Some(run) = self.run_by_id_mut(&run_id) {
                    if let Some(f) = &plan.focus {
                        run.active_stage =
                            Some(transom_core::AiRunStage::Notice { text: f.clone() });
                    }
                    run.active_plan = Some(plan);
                }
            }
            AiAppEvent::StageChanged {
                run_id,
                conversation_id,
                stage,
            } => {
                if let Some(run) = self.run_by_id_mut(&run_id)
                    && let Err(err) = run.state.apply_stage(&stage)
                {
                    log::warn!("应用 UI AI 运行阶段失败（run_id: {run_id}）: {err}");
                }
                if self.run_event_is_visible(&run_id, &conversation_id) {
                    self.run.active_stage = Some(stage);
                } else if let Some(run) = self.run_by_id_mut(&run_id) {
                    run.active_stage = Some(stage);
                }
            }
            AiAppEvent::RunStateChanged { run_id, state, .. } => {
                if let Some(run) = self.run_by_id_mut(&run_id)
                    && let Err(err) = run.state.transition(state)
                {
                    log::warn!("应用 UI AI 运行状态迁移失败（run_id: {run_id}）: {err}");
                }
            }
            AiAppEvent::AcpInstallStatus {
                agent_id,
                running,
                ok,
                detail,
            } => {
                self.config.acp_install_status = Some((agent_id, running, detail));
                if ok == Some(true) {
                    self.view.status_error = None;
                }
            }
            AiAppEvent::AcpModelsProbed {
                agent_id,
                current_model,
                models,
                config_options,
                capabilities,
                warnings,
                error,
            } => {
                let probe_had_error = error
                    .as_ref()
                    .is_some_and(|message| !message.trim().is_empty());
                if let Some(message) = error.as_ref().filter(|message| !message.trim().is_empty()) {
                    self.config.discovery_status = Some(message.clone());
                    self.view.status_error = Some(message.clone());
                } else if !warnings.is_empty() {
                    let message = warnings.join("；");
                    self.config.discovery_status = Some(message.clone());
                    self.view.status_error = Some(message);
                } else {
                    self.config.discovery_status = None;
                    self.view.status_error = None;
                }
                if !self
                    .config
                    .settings
                    .acp_agents
                    .iter()
                    .any(|a| a.id == agent_id)
                    && let Some(preset) = transom_ai_contracts::default_acp_presets()
                        .into_iter()
                        .find(|p| p.id == agent_id)
                {
                    self.config.settings.acp_agents.push(preset);
                }
                if let Some(agent) = self
                    .config
                    .settings
                    .acp_agents
                    .iter_mut()
                    .find(|a| a.id == agent_id)
                {
                    if !models.is_empty() {
                        agent.available_models = models;
                    }
                    if !probe_had_error {
                        agent.config_options = config_options;
                    }
                    if let Some(caps) = capabilities {
                        agent.capabilities = caps;
                    }
                    if let Some(cur) = current_model
                        && !cur.trim().is_empty()
                    {
                        if !agent.available_models.contains(&cur) {
                            agent.available_models.insert(0, cur.clone());
                        }
                        agent.default_model = cur;
                    }
                }
            }
            AiAppEvent::RunStateProbed { .. } => {}
            AiAppEvent::GoalUpdated {
                conversation_id,
                goal,
            } => {
                if let Some(updated) = goal {
                    let should_apply = self
                        .conversation
                        .goals
                        .get(&conversation_id)
                        .is_none_or(|existing| updated.revision >= existing.revision);
                    if should_apply {
                        self.conversation.goals.insert(conversation_id, updated);
                    }
                } else {
                    self.conversation.goals.remove(&conversation_id);
                }
            }
            AiAppEvent::GoalsLoaded { goals, error, .. } => {
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    self.view.status_error = Some(message);
                } else {
                    self.conversation.goals.clear();
                    for goal in goals {
                        self.conversation
                            .goals
                            .insert(goal.conversation_id.clone(), goal);
                    }
                }
            }
            AiAppEvent::GoalActionFailed {
                conversation_id,
                error,
            } => {
                let relevant = conversation_id
                    .as_deref()
                    .is_none_or(|cid| self.conversation_is_current(cid));
                if relevant {
                    self.view.status_error = Some(error);
                }
            }
            AiAppEvent::ConversationBranchSwitched {
                conversation_id,
                error,
                ..
            } => {
                if let Some(error) = error
                    && self.conversation_is_current(&conversation_id)
                {
                    self.view.status_error = Some(error);
                }
            }
            AiAppEvent::ConversationForkFailed {
                conversation_id,
                error,
            } => {
                if self.conversation_is_current(&conversation_id) {
                    self.view.status_error = Some(error);
                }
            }
            AiAppEvent::ConversationForked { .. } => {}
            AiAppEvent::ConversationResourcesLoaded {
                conversation_id,
                scope,
                error,
                ..
            } => {
                let relevant = self
                    .conversation
                    .active_conversation_id
                    .as_deref()
                    .is_none_or(|cid| cid == conversation_id);
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    if relevant {
                        self.view.status_error = Some(message);
                    }
                } else if relevant {
                    self.conversation.resource_scope = scope.unwrap_or_default();
                }
            }
            AiAppEvent::ConversationResourcesUpdated {
                conversation_id,
                scope,
                error,
            } => {
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    if self.conversation_is_current(&conversation_id) {
                        self.view.status_error = Some(message);
                    }
                } else if self.conversation_is_current(&conversation_id) {
                    self.conversation.resource_scope = scope.unwrap_or_default();
                }
            }
            AiAppEvent::ApprovalGrantsLoaded {
                conversation_id,
                grants,
                error,
                ..
            } => {
                let relevant = self
                    .conversation
                    .active_conversation_id
                    .as_deref()
                    .is_none_or(|cid| cid == conversation_id);
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    if relevant {
                        self.view.status_error = Some(message);
                    }
                } else if relevant {
                    self.conversation.approval_grants = grants;
                }
            }
            AiAppEvent::ResourceDiagnosticsLoaded {
                conversation_id,
                items,
                error,
                ..
            } => {
                let relevant = self
                    .conversation
                    .active_conversation_id
                    .as_deref()
                    .is_none_or(|cid| cid == conversation_id);
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    if relevant {
                        self.view.status_error = Some(message);
                    }
                } else if relevant {
                    self.conversation.resource_diagnostics = items;
                }
            }
            AiAppEvent::ResourceDetailLoaded { content, error, .. } => {
                if let Some(message) = error.filter(|text| !text.trim().is_empty()) {
                    self.view.status_error = Some(message);
                } else {
                    self.conversation.resource_detail = content;
                }
            }
            other @ (AiAppEvent::ManagedTaskStarted(_)
            | AiAppEvent::ManagedTaskOutput { .. }
            | AiAppEvent::ManagedTaskFinished { .. }) => {
                let finished_task = match &other {
                    AiAppEvent::ManagedTaskFinished { task_id, .. } => Some(task_id.clone()),
                    _ => None,
                };
                super::task_bar::apply_managed_task_event(self, other);
                if let Some(task_id) = finished_task {
                    self.run
                        .pending_approvals
                        .retain(|approval| approval.run_id != task_id);
                }
            }
            AiAppEvent::TerminalHandoffRequested {
                run_id,
                host_label,
                command,
            } => {
                self.run.handoff_pending = Some((run_id, host_label, command));
            }
            AiAppEvent::ContextCompacted {
                summary,
                context_breakdown,
                ..
            } => self.apply_context_compacted(summary, context_breakdown),
            AiAppEvent::ConversationRolledBack { summary, .. } => {
                self.run.active_stage = Some(transom_core::AiRunStage::Notice { text: summary });
            }
            AiAppEvent::InlineCommandResult { .. } | AiAppEvent::SubagentCompleted { .. } => {}
        }
        outcome
    }
}
