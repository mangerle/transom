//! AI 面板扩展交互动作（压缩、回滚、Plan 模式切换、恢复接管）。

use gpui_kit::gpui::ClipboardItem;
use gpui_kit::*;
use transom_ai_contracts::is_acp_agent_available;
use transom_core::AiCommand;

use super::AiPanelEvent;
use super::composer::{
    ComposerActions, ComposerParams, ExtraHostKey, ExtraHostOption, render_composer,
};
use super::mention_menu::AiMentionKind;
use super::state::{AiActivePopup, AiDrawerTab, AiTargetMode};
use super::view::AiAssistantView;
use crate::app::spawn_blocking_local;
use crate::palette::Palette;

impl AiAssistantView {
    pub(super) fn compact_conversation(&mut self, focus: String, cx: &mut Context<Self>) {
        let Some(conv_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        self.state.view.active_popup = AiActivePopup::None;
        self.send_ai_command(
            AiCommand::CompactConversation {
                conversation_id: conv_id,
                focus_instructions: focus,
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn rollback_checkpoint(&mut self, entry_id: String, cx: &mut Context<Self>) {
        let Some(conv_id) = self.state.conversation.active_conversation_id.clone() else {
            return;
        };
        if self.state.is_conversation_running(&conv_id) {
            return;
        }
        self.send_ai_command(
            AiCommand::RollbackCheckpoint {
                conversation_id: conv_id,
                entry_id,
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn resume_handoff(&mut self, cancelled: bool, cx: &mut Context<Self>) {
        let Some((run_id, _, _)) = self.state.run.handoff_pending.take() else {
            return;
        };
        cx.emit(AiPanelEvent::ResumeHandoffRequested { run_id, cancelled });
        cx.notify();
    }

    pub(super) fn install_acp_agent(&mut self, agent_id: String, cx: &mut Context<Self>) {
        let agent = self
            .state
            .config
            .settings
            .acp_agents
            .iter()
            .find(|a| a.id == agent_id)
            .cloned()
            .or_else(|| {
                transom_ai_contracts::default_acp_presets()
                    .into_iter()
                    .find(|a| a.id == agent_id)
            });
        let Some(agent) = agent else {
            return;
        };
        let install_command = if !agent.install_command.trim().is_empty() {
            agent.install_command
        } else {
            transom_ai_contracts::default_acp_presets()
                .into_iter()
                .find(|p| p.id == agent.id)
                .map(|p| p.install_command)
                .unwrap_or_default()
        };
        if install_command.trim().is_empty() {
            self.state.config.acp_install_status = Some((
                agent_id,
                false,
                rust_i18n::t!("ai.acp_install_no_cmd").to_string(),
            ));
            cx.notify();
            return;
        }
        self.send_ai_command(
            AiCommand::InstallAcpAgent {
                agent_id,
                name: agent.name,
                install_command,
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn handle_handoff_focus_request(&self, command: String, cx: &mut Context<Self>) {
        cx.emit(AiPanelEvent::FocusTerminalForHandoff { command });
    }

    pub(super) fn toggle_card_id(&mut self, id: String, cx: &mut Context<Self>) {
        self.message_stream.update(cx, |stream, cx| {
            stream.toggle_expanded(id, cx);
        });
        cx.notify();
    }

    pub(super) fn copy_text_with_feedback(
        &mut self,
        key: String,
        text: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_key = Some(key.clone());
        self.tasks.copy_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1500))
                .await;
            if let Err(err) = this.update(cx, |this, cx| {
                if this.copied_key.as_deref() == Some(key.as_str()) {
                    this.copied_key = None;
                    this.sync_message_stream(false, false, cx);
                    cx.notify();
                }
            }) {
                log::debug!("复制反馈重置时 AI 面板已关闭: {err}");
            }
        }));
        self.sync_message_stream(false, false, cx);
        cx.notify();
    }

    /// 外壳在活动标签切换或连接状态变更时单向注入活动终端摘要与已连接 SSH 列表。
    pub(crate) fn set_sessions(
        &mut self,
        session: Option<super::state::ActiveAiSessionInfo>,
        connected_sessions: Vec<super::state::ActiveAiSessionInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_changed = self.state.conversation.workspace_active_session != session;
        let list_changed = self.state.conversation.connected_sessions != connected_sessions;
        if !ws_changed && !list_changed {
            return;
        }
        self.state.conversation.workspace_active_session = session;
        self.state.conversation.connected_sessions = connected_sessions;
        self.apply_resolved_session(window, cx);
    }

    /// 切换目标会话选择模式（跟随活动标签页 / 仅全局 / 锁定指定标签页）。
    /// 选中跟随或仅全局时同步保存为默认作用域偏好。
    pub(super) fn select_target_mode(
        &mut self,
        mode: AiTargetMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.view.active_popup = AiActivePopup::None;
        self.state.conversation.pending_pin_session_id = None;
        self.state.conversation.target_mode = mode;
        self.apply_resolved_session(window, cx);
        let scope = match mode {
            AiTargetMode::FollowActiveTab => {
                Some(transom_ai_contracts::DefaultTargetScope::FollowActiveTab)
            }
            AiTargetMode::GlobalOnly => Some(transom_ai_contracts::DefaultTargetScope::GlobalOnly),
            AiTargetMode::PinnedTab(_) => None,
        };
        if let Some(scope) = scope
            && self.state.config.settings.default_target_scope != scope
        {
            self.state.config.settings.default_target_scope = scope;
            self.config_form
                .sync_default_target_scope(scope, window, cx);
            self.persist_settings_reported(cx);
        }
    }

    /// 触发连接未在线的已保存会话，并在连接就绪后自动锁定为 AI 主目标。
    pub(super) fn connect_and_pin_session(
        &mut self,
        session_id: transom_core::SessionId,
        cx: &mut Context<Self>,
    ) {
        self.state.view.active_popup = AiActivePopup::None;
        self.state.conversation.pending_pin_session_id = Some(session_id);
        cx.emit(AiPanelEvent::ConnectAndPinSession { session_id });
        cx.notify();
    }

    pub(super) fn apply_resolved_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.conversation.sync_resolved_session() {
            cx.notify();
            return;
        }
        let scope = self.state.current_scope();
        let host_id = match scope {
            transom_ai_contracts::SessionScope::Host(id) => Some(id),
            transom_ai_contracts::SessionScope::Local => Some("local".to_owned()),
            transom_ai_contracts::SessionScope::Global => None,
        };
        self.state.conversation.memory_load_seq =
            self.state.conversation.memory_load_seq.wrapping_add(1);
        let load_seq = self.state.conversation.memory_load_seq;
        let store = self.ai_store.clone();
        self.tasks.memory_load = Some(cx.spawn_in(window, async move |this, cx| {
            let loaded = spawn_blocking_local(move || store.load_memory(host_id.as_deref())).await;
            let loaded = loaded.unwrap_or_else(|| {
                Err(transom_ai_contracts::AiError::StorageFailed {
                    target: "ai_memory_load".to_owned(),
                    reason: rust_i18n::t!("ai.background_task_failed").to_string(),
                })
            });
            if this
                .update_in(cx, |this, window, cx| {
                    if this.state.conversation.memory_load_seq != load_seq {
                        return;
                    }
                    match loaded {
                        Ok(memory) => {
                            this.state.memory = memory;
                            let global_text = this.state.memory.global_markdown.clone();
                            let host_text = this.state.memory.host_markdown.clone();
                            this.memory_form
                                .global_mem_input
                                .update(cx, |input, cx| input.set_value(global_text, window, cx));
                            this.memory_form
                                .host_mem_input
                                .update(cx, |input, cx| input.set_value(host_text, window, cx));
                        }
                        Err(err) => {
                            this.state.view.status_error = Some(
                                rust_i18n::t!("ai.load_local_data_failed", error = err.to_string())
                                    .to_string(),
                            );
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("AI 记忆读取完成时视图已关闭，结果被丢弃");
            }
        }));
        cx.notify();
    }

    /// 外壳注入用于 `@` 提及补全的可用目标列表（SSH 会话、容器引擎与本机）。
    pub(crate) fn set_mention_candidates(
        &mut self,
        candidates: Vec<super::state::AiMentionCandidate>,
        cx: &mut Context<Self>,
    ) {
        if self.state.composer.mention_candidates == candidates {
            return;
        }
        self.state.composer.mention_candidates = candidates;
        cx.notify();
    }

    pub(super) fn render_chat_composer(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let active_acp = self.active_acp_agent();
        let base_model_label = if let Some(agent) = &active_acp {
            if !agent.default_model.trim().is_empty() {
                agent.default_model.clone()
            } else {
                transom_ai_contracts::default_acp_presets()
                    .into_iter()
                    .find(|p| p.id == agent.id)
                    .map(|p| p.default_model)
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| agent.name.clone())
            }
        } else {
            self.state
                .config
                .settings
                .resolve_model(&self.state.config.selected_model_id)
                .map(|(_, m)| m.display_label().to_owned())
                .unwrap_or_else(|| rust_i18n::t!("ai.no_model").to_string())
        };
        let model_label = if active_acp.is_none() {
            match self.state.config.selected_effort {
                Some(eff) => format!("{base_model_label} · {}", eff.as_str()),
                None => base_model_label,
            }
        } else {
            base_model_label
        };
        let active_acp_id = self.state.config.active_acp_agent_id.clone();
        let acp_missing_warning = active_acp.as_ref().and_then(|agent| {
            (!is_acp_agent_available(&agent))
                .then(|| (agent.id.clone(), agent.name.clone(), agent.command.clone()))
        });
        let acp_label = active_acp
            .map(|a| a.name)
            .unwrap_or_else(|| rust_i18n::t!("ai.acp_builtin_mode").to_string());
        let primary_tab = self
            .state
            .conversation
            .active_session
            .as_ref()
            .map(|s| s.tab_id);
        let mut extra_host_options: Vec<ExtraHostOption> = self
            .state
            .conversation
            .connected_sessions
            .iter()
            .filter(|s| Some(s.tab_id) != primary_tab)
            .map(|s| ExtraHostOption {
                key: ExtraHostKey::Tab(s.tab_id),
                host_name: s.host_name.clone(),
                selected: self.state.conversation.extra_scope_tabs.contains(&s.tab_id),
            })
            .collect();
        for sid in &self.state.conversation.extra_scope_sessions {
            if let Some(c) = self.state.composer.mention_candidates.iter().find(|c| {
                matches!(
                    c.kind,
                    AiMentionKind::SshHost {
                        connected: false,
                        session_id,
                    } if session_id == *sid
                )
            }) {
                extra_host_options.push(ExtraHostOption {
                    key: ExtraHostKey::SavedSession(*sid),
                    host_name: c.label.clone(),
                    selected: true,
                });
            }
        }

        let view = cx.entity();
        let (
            v_stop,
            v_popup,
            v_unpin,
            v_extra,
            v_builtin,
            v_cfg,
            v_install,
            v_rm_att,
            v_prev_img,
            v_paste,
            v_drop,
        ) = (
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
            view.clone(),
        );

        let is_current_running = self.state.active_run_is_current();
        let running_tasks_count = if is_current_running {
            self.state
                .run
                .managed_tasks
                .iter()
                .filter(|t| t.dto.status == transom_core::AiManagedTaskStatus::Running)
                .count()
        } else {
            0
        };
        let v_pill_plan = view.clone();
        let v_pill_tasks = view.clone();
        let focus_label = is_current_running
            .then(|| {
                self.state
                    .run
                    .active_stage
                    .as_ref()
                    .map(super::stage::stage_label)
            })
            .flatten();
        let status_header = super::plan_card::render_status_pills_row(
            super::plan_card::StatusPillsParams {
                plan: is_current_running
                    .then_some(self.state.run.active_plan.as_ref())
                    .flatten(),
                focus: focus_label.as_deref(),
                plan_expanded: self.state.view.status_panel_expanded,
                running_tasks_count,
                tasks_expanded: self.state.run.tasks_drawer_expanded,
                p,
            },
            move |_, cx| {
                v_pill_plan.update(cx, |this, cx| {
                    this.state.view.status_panel_expanded = !this.state.view.status_panel_expanded;
                    if this.state.view.status_panel_expanded {
                        this.state.run.tasks_drawer_expanded = false;
                    }
                    cx.notify();
                });
            },
            move |_, cx| {
                v_pill_tasks.update(cx, |this, cx| {
                    this.state.run.tasks_drawer_expanded = !this.state.run.tasks_drawer_expanded;
                    if this.state.run.tasks_drawer_expanded {
                        this.state.view.status_panel_expanded = false;
                    }
                    cx.notify();
                });
            },
        );

        render_composer(
            ComposerParams {
                input: &self.composer_input,
                is_running: is_current_running,
                model_label,
                execution_mode: self.state.config.execution_mode,
                target_mode: self.state.conversation.target_mode,
                active_session: self.state.conversation.active_session.as_ref(),
                acp_label,
                active_acp_id,
                acp_missing_warning,
                acp_install_status: self.state.config.acp_install_status.as_ref(),
                active_popup: self.state.view.active_popup,
                toolbar_popover: self.render_toolbar_popover(p, cx),
                pending_attachments: &self.state.composer.pending_attachments,
                metrics: &self.state.conversation.metrics,
                context_window: self.active_context_window(),
                extra_host_options,
                status_header,
                p,
            },
            ComposerActions {
                on_send: Box::new(move |w, cx| {
                    view.update(cx, |this, cx| this.send_from_composer(w, cx));
                }),
                on_stop: Box::new(move |_, cx| {
                    v_stop.update(cx, |this, cx| this.cancel_running(cx));
                }),
                on_toggle_popup: Box::new(move |popup, _, cx| {
                    v_popup.update(cx, |this, cx| this.toggle_popup(popup, cx));
                }),
                on_unpin_target: Box::new(move |w, cx| {
                    v_unpin.update(cx, |this, cx| {
                        this.select_target_mode(AiTargetMode::FollowActiveTab, w, cx);
                    });
                }),
                on_toggle_extra_host: Box::new(move |key, _, cx| {
                    v_extra.update(cx, |this, cx| match key {
                        ExtraHostKey::Tab(tid) => this.toggle_extra_scope_tab(tid, cx),
                        ExtraHostKey::SavedSession(sid) => this.toggle_extra_scope_session(sid, cx),
                    });
                }),
                on_switch_builtin: Box::new(move |_, cx| {
                    v_builtin.update(cx, |this, cx| this.select_acp_agent(None, cx));
                }),
                on_open_config: Box::new(move |_, cx| {
                    v_cfg.update(cx, |this, cx| {
                        this.state.view.active_popup = AiActivePopup::None;
                        this.state.view.drawer = AiDrawerTab::Config;
                        cx.notify();
                    });
                }),
                on_install_acp: Box::new(move |id, _, cx| {
                    v_install.update(cx, |this, cx| this.install_acp_agent(id, cx));
                }),
                on_remove_attachment: Box::new(move |id, _, cx| {
                    v_rm_att.update(cx, |this, cx| this.remove_attachment(&id, cx));
                }),
                on_preview_image: Box::new(move |title, b64, _, cx| {
                    v_prev_img.update(cx, |this, cx| this.open_image_preview(title, b64, cx));
                }),
                on_paste_item: Box::new(move |item, w, cx| {
                    v_paste.update(cx, |this, cx| this.handle_paste_item(item, w, cx))
                }),
                on_drop_paths: Box::new(move |paths, w, cx| {
                    v_drop.update(cx, |this, cx| this.handle_dropped_paths(paths, w, cx));
                }),
            },
        )
    }
}
