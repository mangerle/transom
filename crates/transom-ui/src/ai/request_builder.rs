//! 运行请求构造器：统一普通发送与重新生成对模型、目标会话及扩展主机参数的装配。

use transom_core::{AiHostTargetDto, AiPromptRequest, AiPromptTargetKind, HostProtection, TabId};

use super::view::AiAssistantView;

impl AiAssistantView {
    /// 构造一次控制平面提问请求，供普通发送与重新生成共用。
    pub(in crate::app::ai) fn build_prompt_request(
        &self,
        run_id: String,
        prompt: String,
        images_base64: Vec<(String, String)>,
        attachment_text: Option<(String, String)>,
        regenerate_from_entry_id: Option<String>,
    ) -> AiPromptRequest {
        let effective_model_id = if let Some(acp_id) = &self.state.config.active_acp_agent_id {
            self.state
                .config
                .settings
                .acp_agents
                .iter()
                .find(|a| &a.id == acp_id)
                .map(|a| format!("acp:{}", a.default_model))
                .unwrap_or_else(|| self.state.config.selected_model_id.clone())
        } else {
            self.state.config.selected_model_id.clone()
        };
        let session = self.state.conversation.active_session.as_ref();
        AiPromptRequest {
            run_id,
            conversation_id: self.state.conversation.active_conversation_id.clone(),
            tab_id: session.map(|s| s.tab_id),
            session_id: session.map(|s| s.session_id),
            target_kind: session
                .map(|s| s.prompt_target_kind())
                .unwrap_or(AiPromptTargetKind::Global),
            host_name: session.map(|s| s.host_name.clone()),
            login: session.map(|s| s.login.clone()),
            platform: session.map(|s| s.platform.clone()),
            protection: session
                .map(|s| s.protection)
                .unwrap_or(HostProtection::Normal),
            model_id: effective_model_id,
            effort: if let Some(agent) = self.active_acp_agent() {
                agent.default_effort
            } else {
                self.state
                    .config
                    .selected_effort
                    .map(|e| e.as_str().to_owned())
            },
            prompt,
            images_base64,
            attachment_text,
            extra_hosts: self.collect_request_extra_hosts(),
            acp_agent_id: self.state.config.active_acp_agent_id.clone(),
            plan_mode: false,
            regenerate_from_entry_id,
        }
    }

    /// 收集本次请求参与协同的额外主机目标，供跨主机工具自动连接。
    fn collect_request_extra_hosts(&self) -> Vec<AiHostTargetDto> {
        let mut hosts: Vec<AiHostTargetDto> = self
            .state
            .conversation
            .connected_sessions
            .iter()
            .filter(|s| self.state.conversation.extra_scope_tabs.contains(&s.tab_id))
            .map(|s| AiHostTargetDto {
                tab_id: s.tab_id,
                session_id: s.session_id,
                host_name: s.host_name.clone(),
                login: s.login.clone(),
                platform: s.platform.clone(),
                protection: s.protection,
            })
            .collect();
        let primary_sid = self
            .state
            .conversation
            .active_session
            .as_ref()
            .map(|s| s.session_id);
        for sid in &self.state.conversation.extra_scope_sessions {
            if Some(*sid) == primary_sid || hosts.iter().any(|h| h.session_id == *sid) {
                continue;
            }
            if let Some(c) = self.state.composer.mention_candidates.iter().find(|c| {
                matches!(
                    c.kind,
                    super::mention_menu::AiMentionKind::SshHost {
                        connected: false,
                        session_id,
                    } if session_id == *sid
                )
            }) {
                hosts.push(AiHostTargetDto {
                    tab_id: TabId::new(),
                    session_id: *sid,
                    host_name: c.label.clone(),
                    login: c.detail.clone(),
                    platform: "linux".to_owned(),
                    protection: HostProtection::Normal,
                });
            }
        }
        hosts
    }
}
