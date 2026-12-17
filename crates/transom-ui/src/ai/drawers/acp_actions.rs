//! ACP Agent 选择、预设套用与动态推理等级配置动作。

use gpui_kit::*;
use transom_ai_contracts::default_acp_presets;

use crate::app::ai::state::{AiActivePopup, AiDrawerTab};
use crate::app::ai::view::AiAssistantView;

impl AiAssistantView {
    /// 选择 ACP 动态推理等级配置值。
    pub(in crate::app::ai) fn select_acp_effort(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(acp_id) = self.state.config.active_acp_agent_id.clone()
            && let Some(agent) = self
                .state
                .config
                .settings
                .acp_agents
                .iter_mut()
                .find(|agent| agent.id == acp_id)
        {
            agent.default_effort = Some(value.clone());
            if let Some(option) = agent
                .config_options
                .iter_mut()
                .find(|option| option.is_reasoning_option())
            {
                option.current_value = Some(value);
            }
        }
        self.persist_settings_reported(cx);
    }

    pub(in crate::app::ai) fn apply_acp_preset(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let presets = default_acp_presets();
        let Some(agent) = presets.get(idx) else {
            return;
        };
        self.config_form.selected_acp_idx = idx;
        let line = if agent.args.is_empty() {
            agent.command.clone()
        } else {
            format!("{} {}", agent.command, agent.args.join(" "))
        };
        self.config_form
            .acp_cmd_input
            .update(cx, |i, cx| i.set_value(line, window, cx));
        cx.notify();
    }

    pub(in crate::app::ai) fn save_acp_from_drawer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let presets = default_acp_presets();
        let base = presets
            .get(self.config_form.selected_acp_idx)
            .cloned()
            .unwrap_or_default();
        let raw_cmd = self.config_form.acp_cmd_input.read(cx).value().to_string();
        let parts: Vec<String> = raw_cmd.split_whitespace().map(str::to_owned).collect();
        let Some(cmd) = parts.first().cloned() else {
            return;
        };
        let mut agent = base;
        agent.command = cmd;
        agent.args = parts.into_iter().skip(1).collect();
        agent.enabled = true;
        let agent_id = agent.id.clone();
        self.state
            .config
            .settings
            .acp_agents
            .retain(|a| a.id != agent_id);
        self.state.config.settings.acp_agents.push(agent);
        self.state.config.settings.active_acp_agent_id = Some(agent_id.clone());
        self.state.config.active_acp_agent_id = Some(agent_id);
        self.persist_settings_reported(cx);
        self.state.view.drawer = AiDrawerTab::Chat;
        cx.notify();
    }

    pub(in crate::app::ai) fn select_acp_agent(
        &mut self,
        agent_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = &agent_id
            && !self
                .state
                .config
                .settings
                .acp_agents
                .iter()
                .any(|a| &a.id == id)
            && let Some(mut preset) = default_acp_presets().into_iter().find(|p| &p.id == id)
        {
            preset.enabled = true;
            self.state.config.settings.acp_agents.push(preset);
        }
        self.state.config.active_acp_agent_id = agent_id.clone();
        self.state.config.settings.active_acp_agent_id = agent_id.clone();
        self.state.view.active_popup = AiActivePopup::None;
        self.persist_settings_reported(cx);
        if agent_id.is_some() {
            self.probe_active_acp_agent(cx);
        }
    }
}
