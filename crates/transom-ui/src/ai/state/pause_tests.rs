//! AI 运行达到内部轮次上限后的可恢复暂停状态测试。

use super::AiPanelState;
use transom_core::AiAppEvent;

#[test]
fn paused_finish_marks_current_conversation_as_resumable() {
    let mut state = AiPanelState::default();
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    state.begin_run("run-1".to_owned(), Some("conv-1".to_owned()));
    state.apply_app_event(AiAppEvent::RunStarted {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        title: "长任务".to_owned(),
        user_entry_id: "entry-1".to_owned(),
    });

    state.apply_app_event(AiAppEvent::RunFinished {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        error: Some("已达到轮次上限".to_owned()),
        cancelled: false,
        paused: true,
    });

    assert!(state.view.status_paused);
    assert_eq!(state.view.status_error.as_deref(), Some("已达到轮次上限"));
}

#[test]
fn background_pause_is_retained_until_the_conversation_is_restored() {
    let mut state = AiPanelState::default();
    state.begin_run("run-1".to_owned(), Some("conv-1".to_owned()));
    state.apply_app_event(AiAppEvent::RunStarted {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        title: "后台长任务".to_owned(),
        user_entry_id: "entry-1".to_owned(),
    });
    state.conversation.active_conversation_id = Some("conv-2".to_owned());

    state.apply_app_event(AiAppEvent::RunFinished {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        error: Some("已达到轮次上限".to_owned()),
        cancelled: false,
        paused: true,
    });
    assert!(!state.view.status_paused);

    state.restore_background_pause("conv-1");
    assert!(state.view.status_paused);
}

#[test]
fn cancelled_finish_sets_distinct_cancel_state_without_pause() {
    let mut state = AiPanelState::default();
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    state.begin_run("run-1".to_owned(), Some("conv-1".to_owned()));
    state.apply_app_event(AiAppEvent::RunFinished {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        error: None,
        cancelled: true,
        paused: false,
    });
    assert!(state.view.status_cancelled);
    assert!(!state.view.status_paused);
    assert!(state.view.status_error.is_none());
    state.view.clear_status();
    assert!(!state.view.status_cancelled);
}
