//! AI 面板活动目标与作用域解析回归测试。

use super::{ActiveAiSessionInfo, ActiveAiSessionKind, AiPanelState};
use transom_ai_contracts::SessionScope;
use transom_core::{AiPromptTargetKind, HostProtection, SessionId, TabId};

fn local_session() -> ActiveAiSessionInfo {
    ActiveAiSessionInfo {
        kind: ActiveAiSessionKind::Local,
        tab_id: TabId::new(),
        session_id: SessionId::new(),
        host_name: "Local Terminal".to_owned(),
        login: "wangle".to_owned(),
        platform: "linux".to_owned(),
        protection: HostProtection::Normal,
        connected: true,
    }
}

#[test]
fn follow_mode_resolves_local_terminal_as_local_scope() {
    let local = local_session();
    let mut state = AiPanelState::default();
    state.conversation.workspace_active_session = Some(local);

    assert!(state.conversation.sync_resolved_session());
    assert_eq!(
        state.conversation.active_session.as_ref().map(|s| s.kind),
        Some(ActiveAiSessionKind::Local)
    );
    assert_eq!(state.current_scope(), SessionScope::Local);
    assert_eq!(
        state
            .conversation
            .active_session
            .as_ref()
            .map(|session| session.prompt_target_kind()),
        Some(AiPromptTargetKind::Local)
    );
    assert_eq!(
        state
            .conversation
            .active_session
            .as_ref()
            .map(|session| session.memory_scope_id()),
        Some("local".to_owned())
    );
}
