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
        agent_id: "claude".to_owned(),
        current_model: Some("claude-sonnet".to_owned()),
        models: vec!["claude-sonnet".to_owned()],
        warnings: Vec::new(),
        error: None,
    });

    assert!(state.view.status_error.is_none());
    assert!(state.config.discovery_status.is_none());
}
