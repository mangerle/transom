//! 资源与权限诊断抽屉动作：会话白名单、全局启停、资源读取与授权撤销。

use gpui_kit::*;
use transom_core::{
    AiCommand, AiConversationResourceScope, AiMcpServerConfig, AiPanelCapability, AiResourceKind,
};

use super::state::AiDrawerTab;
use super::view::AiAssistantView;

impl AiAssistantView {
    /// 打开资源与权限诊断抽屉并刷新当前会话范围、授权缓存与诊断列表。
    pub(in crate::app::ai) fn open_resources_drawer(&mut self, cx: &mut Context<Self>) {
        self.state.view.active_popup = super::state::AiActivePopup::None;
        self.state.view.drawer = AiDrawerTab::Resources;
        self.load_resources_panel(cx);
        cx.notify();
    }

    /// 请求刷新资源面板的三类数据。
    pub(in crate::app::ai) fn load_resources_panel(&mut self, cx: &mut Context<Self>) {
        let conversation_id = self
            .state
            .conversation
            .active_conversation_id
            .clone()
            .unwrap_or_default();
        for command in [
            AiCommand::LoadConversationResources {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id: conversation_id.clone(),
            },
            AiCommand::LoadApprovalGrants {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id: conversation_id.clone(),
            },
            AiCommand::LoadResourceDiagnostics {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id,
            },
        ] {
            self.send_ai_command(command, cx);
        }
    }

    fn save_conversation_resource_scope(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.resources_no_conversation").to_string());
            cx.notify();
            return;
        };
        let scope = self.state.conversation.resource_scope.clone().normalized();
        self.state.conversation.resource_scope = scope.clone();
        self.send_ai_command(
            AiCommand::SaveConversationResources {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id,
                scope,
            },
            cx,
        );
        cx.notify();
    }

    /// 切换当前会话对指定技能的允许状态。
    pub(in crate::app::ai) fn toggle_session_skill(
        &mut self,
        skill_id: &str,
        cx: &mut Context<Self>,
    ) {
        let all_ids: Vec<String> = self
            .state
            .conversation
            .resource_diagnostics
            .iter()
            .filter(|item| item.kind == AiResourceKind::Skill)
            .map(|item| item.id.clone())
            .collect();
        let mut scope = self.state.conversation.resource_scope.clone();
        toggle_id_list(&mut scope.allowed_skills, &all_ids, skill_id);
        self.state.conversation.resource_scope = scope;
        self.save_conversation_resource_scope(cx);
    }

    /// 切换当前会话对指定工具的允许状态。
    pub(in crate::app::ai) fn toggle_session_tool(
        &mut self,
        tool_name: &str,
        cx: &mut Context<Self>,
    ) {
        let all_ids: Vec<String> = self
            .state
            .conversation
            .resource_diagnostics
            .iter()
            .filter(|item| item.kind == AiResourceKind::Tool)
            .map(|item| item.id.clone())
            .collect();
        let mut scope = self.state.conversation.resource_scope.clone();
        toggle_id_list(&mut scope.allowed_tools, &all_ids, tool_name);
        self.state.conversation.resource_scope = scope;
        self.save_conversation_resource_scope(cx);
    }

    /// 切换当前会话对指定 MCP Server 的允许状态。
    pub(in crate::app::ai) fn toggle_session_mcp(
        &mut self,
        server_id: &str,
        cx: &mut Context<Self>,
    ) {
        let mut all_ids: Vec<String> = self
            .state
            .conversation
            .resource_diagnostics
            .iter()
            .filter(|item| item.kind == AiResourceKind::McpServer)
            .map(|item| item.id.clone())
            .collect();
        if !all_ids.iter().any(|id| id == "transom") {
            all_ids.push("transom".to_owned());
        }
        let mut scope = self.state.conversation.resource_scope.clone();
        toggle_id_list(&mut scope.allowed_mcp_servers, &all_ids, server_id);
        self.state.conversation.resource_scope = scope;
        self.save_conversation_resource_scope(cx);
    }

    /// 切换当前会话对指定扩展能力的允许状态。
    pub(in crate::app::ai) fn toggle_session_capability(
        &mut self,
        capability: AiPanelCapability,
        cx: &mut Context<Self>,
    ) {
        let mut scope = self.state.conversation.resource_scope.clone();
        let mut list = match &scope.allowed_capabilities {
            Some(list) => list.clone(),
            None => AiPanelCapability::ALL.to_vec(),
        };
        if let Some(index) = list.iter().position(|item| *item == capability) {
            list.remove(index);
        } else {
            list.push(capability);
        }
        scope.allowed_capabilities = Some(list);
        self.state.conversation.resource_scope = scope;
        self.save_conversation_resource_scope(cx);
    }

    /// 恢复会话资源范围为继承全局默认。
    pub(in crate::app::ai) fn reset_resource_scope(&mut self, cx: &mut Context<Self>) {
        self.state.conversation.resource_scope = AiConversationResourceScope::default();
        self.save_conversation_resource_scope(cx);
    }

    /// 全局启用/禁用技能、MCP Server 或 ACP Agent，并异步持久化设置。
    pub(in crate::app::ai) fn toggle_resource_enabled(
        &mut self,
        kind: AiResourceKind,
        id: &str,
        enable: bool,
        cx: &mut Context<Self>,
    ) {
        match kind {
            AiResourceKind::Skill => {
                let settings = &mut self.state.config.settings;
                settings
                    .disabled_skills
                    .retain(|skill| !skill.trim_start_matches('/').eq_ignore_ascii_case(id));
                if !enable {
                    settings.disabled_skills.push(id.to_owned());
                }
            }
            AiResourceKind::McpServer => {
                if let Some(server) = self
                    .state
                    .config
                    .settings
                    .mcp_servers
                    .iter_mut()
                    .find(|server| server.id == id)
                {
                    server.enabled = enable;
                }
            }
            AiResourceKind::AcpAgent => {
                if let Some(agent) = self
                    .state
                    .config
                    .settings
                    .acp_agents
                    .iter_mut()
                    .find(|agent| agent.id == id)
                {
                    agent.enabled = enable;
                }
            }
            AiResourceKind::Tool => return,
        }
        if let Some(item) = self
            .state
            .conversation
            .resource_diagnostics
            .iter_mut()
            .find(|item| item.kind == kind && item.id == id)
        {
            item.enabled = enable;
            item.allowed_in_session = enable && item.available;
        }
        self.persist_settings_reported(cx);
    }

    /// 读取指定资源详情并展示在诊断抽屉内。
    pub(in crate::app::ai) fn read_resource_detail(
        &mut self,
        kind: AiResourceKind,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let conversation_id = self
            .state
            .conversation
            .active_conversation_id
            .clone()
            .unwrap_or_default();
        self.send_ai_command(
            AiCommand::ReadResourceDetail {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id,
                kind,
                id: id.to_owned(),
            },
            cx,
        );
        cx.notify();
    }

    /// 触发 ACP Agent 安装任务。
    pub(in crate::app::ai) fn install_acp_resource(
        &mut self,
        agent_id: &str,
        name: &str,
        install_command: &str,
        cx: &mut Context<Self>,
    ) {
        self.send_ai_command(
            AiCommand::InstallAcpAgent {
                agent_id: agent_id.to_owned(),
                name: name.to_owned(),
                install_command: install_command.to_owned(),
            },
            cx,
        );
        cx.notify();
    }

    /// 撤销单条审批授权缓存。
    pub(in crate::app::ai) fn revoke_approval_grant(
        &mut self,
        grant: transom_core::AiApprovalGrantDto,
        cx: &mut Context<Self>,
    ) {
        let conversation_id = self
            .state
            .conversation
            .active_conversation_id
            .clone()
            .unwrap_or_default();
        self.send_ai_command(
            AiCommand::RevokeApprovalGrant {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id,
                namespace: grant.namespace,
                host_id: grant.host_id,
                protection: grant.protection,
                prefix: grant.prefix,
            },
            cx,
        );
        cx.notify();
    }

    /// 清空当前会话全部审批授权缓存。
    pub(in crate::app::ai) fn clear_approval_grants(&mut self, cx: &mut Context<Self>) {
        let conversation_id = self
            .state
            .conversation
            .active_conversation_id
            .clone()
            .unwrap_or_default();
        self.send_ai_command(
            AiCommand::ClearConversationApprovalGrants {
                request_id: uuid::Uuid::new_v4().to_string(),
                conversation_id,
            },
            cx,
        );
        cx.notify();
    }

    /// 从抽屉表单添加全局 MCP Server 配置并持久化。
    pub(in crate::app::ai) fn add_mcp_server_from_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = &self.resource_form;
        let config = AiMcpServerConfig {
            id: form.id_input.read(cx).value().to_string(),
            name: form.name_input.read(cx).value().to_string(),
            command: form.command_input.read(cx).value().to_string(),
            args: form
                .args_input
                .read(cx)
                .value()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            enabled: true,
        };
        let normalized = match config.normalized() {
            Ok(config) => config,
            Err(error) => {
                self.state.view.status_error = Some(error);
                cx.notify();
                return;
            }
        };
        if self
            .state
            .config
            .settings
            .mcp_servers
            .iter()
            .any(|server| server.id == normalized.id)
        {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.resources_mcp_invalid").to_string());
            cx.notify();
            return;
        }
        self.state
            .config
            .settings
            .mcp_servers
            .push(normalized.clone());
        self.state
            .conversation
            .resource_diagnostics
            .push(transom_core::AiResourceDiagnostic {
                kind: AiResourceKind::McpServer,
                id: normalized.id.clone(),
                name: normalized.name.clone(),
                enabled: normalized.enabled,
                available: true,
                allowed_in_session: true,
                detail: format!("{} {}", normalized.command, normalized.args.join(" "))
                    .trim()
                    .to_owned(),
                install_command: None,
            });
        for input in [
            &form.id_input,
            &form.name_input,
            &form.command_input,
            &form.args_input,
        ] {
            input.update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        self.persist_settings_reported(cx);
    }

    /// 移除全局 MCP Server 配置。
    pub(in crate::app::ai) fn remove_mcp_server(&mut self, id: &str, cx: &mut Context<Self>) {
        self.state
            .config
            .settings
            .mcp_servers
            .retain(|server| server.id != id);
        self.state
            .conversation
            .resource_diagnostics
            .retain(|item| !(item.kind == AiResourceKind::McpServer && item.id == id));
        self.persist_settings_reported(cx);
    }
}

fn toggle_id_list(list: &mut Option<Vec<String>>, all_ids: &[String], target: &str) {
    let mut values = match list {
        Some(items) => items.clone(),
        None => all_ids.to_vec(),
    };
    if let Some(index) = values.iter().position(|item| item == target) {
        values.remove(index);
    } else {
        values.push(target.to_owned());
    }
    *list = Some(values);
}
