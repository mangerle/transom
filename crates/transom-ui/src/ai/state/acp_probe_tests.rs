//! ACP 模型探测结果在 UI 状态层的可见性测试。

use transom_core::AiAppEvent;

use super::AiPanelState;

#[test]
fn acp_probe_error_is_visible_to_the_user() {
    let mut state = AiPanelState::default();
    state.apply_app_event(AiAppEvent::AcpModelsProbed {
        agent_id: "claude".to_owned(),
        current_model: None,
        models: Vec::new(),
        config_options: Vec::new(),
        capabilities: None,
        warnings: Vec::new(),
        error: Some("ACP 协议探测失败: 命令不存在".to_owned()),
    });

    assert_eq!(
        state.config.discovery_status.as_deref(),
        Some("ACP 协议探测失败: 命令不存在")
    );
    assert_eq!(
        state.view.status_error.as_deref(),
        Some("ACP 协议探测失败: 命令不存在")
    );
}

#[test]
fn successful_probe_clears_previous_visible_error() {
    let mut state = AiPanelState::default();
    state.view.status_error = Some("旧探测错误".to_owned());
    state.config.discovery_status = Some("旧探测错误".to_owned());
    state.apply_app_event(AiAppEvent::AcpModelsProbed {
        agent_id: "claude-code".to_owned(),
        current_model: Some("claude-sonnet".to_owned()),
        models: vec!["claude-sonnet".to_owned()],
        capabilities: Some(transom_core::AcpCapabilities {
            image_input: true,
            ..Default::default()
        }),
        config_options: vec![transom_core::AcpConfigOption {
            id: "model".to_owned(),
            category: "model".to_owned(),
            options: vec![transom_core::AcpSelectOption {
                value: "claude-sonnet".to_owned(),
                label: "Claude Sonnet".to_owned(),
            }],
            ..Default::default()
        }],
        warnings: Vec::new(),
        error: None,
    });

    assert!(state.view.status_error.is_none());
    assert!(state.config.discovery_status.is_none());
    let agent = state
        .config
        .settings
        .acp_agents
        .iter()
        .find(|agent| agent.id == "claude-code")
        .expect("探测成功后应创建 ACP Agent 配置");
    assert!(agent.capabilities.image_input);
    assert_eq!(agent.config_options.len(), 1);
}
