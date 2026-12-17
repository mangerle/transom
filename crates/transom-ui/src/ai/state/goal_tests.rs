//! 会话长期目标事件在 UI 状态层的合并、版本保护与错误提示测试。

use transom_core::{AiAppEvent, AiGoal, AiGoalDraft};

use super::AiPanelState;

fn goal(title: &str) -> AiGoal {
    AiGoal::create(
        "conv-1",
        &AiGoalDraft {
            title: title.to_owned(),
            ..Default::default()
        },
        100,
    )
    .expect("应创建目标")
}

#[test]
fn goal_updates_respect_revision_and_clear_removes_goal() {
    let mut state = AiPanelState::default();
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    let original = goal("原始目标");
    state.apply_app_event(AiAppEvent::GoalUpdated {
        conversation_id: "conv-1".to_owned(),
        goal: Some(original.clone()),
    });
    assert_eq!(
        state.active_goal().map(|goal| goal.title.as_str()),
        Some("原始目标")
    );

    let mut updated = original.clone();
    updated.revision = 2;
    updated.title = "更新目标".to_owned();
    state.apply_app_event(AiAppEvent::GoalUpdated {
        conversation_id: "conv-1".to_owned(),
        goal: Some(updated),
    });
    assert_eq!(
        state.active_goal().map(|goal| goal.title.as_str()),
        Some("更新目标")
    );

    state.apply_app_event(AiAppEvent::GoalUpdated {
        conversation_id: "conv-1".to_owned(),
        goal: Some(original),
    });
    assert_eq!(
        state.active_goal().map(|goal| goal.title.as_str()),
        Some("更新目标")
    );

    state.apply_app_event(AiAppEvent::GoalUpdated {
        conversation_id: "conv-1".to_owned(),
        goal: None,
    });
    assert!(state.active_goal().is_none());
}

#[test]
fn goals_snapshot_and_action_failure_are_scoped_to_current_conversation() {
    let mut state = AiPanelState::default();
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    let loaded = goal("快照目标");
    state.apply_app_event(AiAppEvent::GoalsLoaded {
        request_id: "req-1".to_owned(),
        goals: vec![loaded.clone()],
        error: None,
    });
    assert_eq!(
        state.active_goal().map(|goal| goal.title.as_str()),
        Some("快照目标")
    );

    state.apply_app_event(AiAppEvent::GoalsLoaded {
        request_id: "req-2".to_owned(),
        goals: Vec::new(),
        error: Some("读取失败".to_owned()),
    });
    assert_eq!(state.view.status_error.as_deref(), Some("读取失败"));
    assert_eq!(
        state.active_goal().map(|goal| goal.title.as_str()),
        Some("快照目标")
    );

    state.view.status_error = None;
    state.apply_app_event(AiAppEvent::GoalActionFailed {
        conversation_id: Some("conv-other".to_owned()),
        error: "其他会话失败".to_owned(),
    });
    assert!(state.view.status_error.is_none());
    state.apply_app_event(AiAppEvent::GoalActionFailed {
        conversation_id: Some("conv-1".to_owned()),
        error: "当前会话失败".to_owned(),
    });
    assert_eq!(state.view.status_error.as_deref(), Some("当前会话失败"));
}
