//! 消息流交互场景测试：发送、工具进度、审批、停止确认与失败恢复的纯状态闭环。

use transom_core::{AiAppEvent, AiApprovalDto, AiRunState, AiToolCardDto, HostProtection};

use super::super::{AiPanelState, MessageStreamModel, UiChatItem, UserMessageDelivery};

fn approval(run_id: &str) -> AiApprovalDto {
    AiApprovalDto {
        request_id: "approval-1".to_owned(),
        run_generation: 1,
        goal_id: None,
        owner_run_id: run_id.to_owned(),
        conversation_id: Some("conv-1".to_owned()),
        run_id: run_id.to_owned(),
        tool_name: "remote_exec".to_owned(),
        host_label: "web-01".to_owned(),
        protection: HostProtection::Normal,
        risk_label: "写操作".to_owned(),
        is_destructive: false,
        title: "重启 nginx".to_owned(),
        detail: "systemctl restart nginx".to_owned(),
        diff_preview: None,
        requires_fresh_approval: false,
        suggested_prefix: Some("systemctl".to_owned()),
        impact_note: None,
    }
}

fn started_user_delivery(stream: &MessageStreamModel) -> UserMessageDelivery {
    match &stream.items()[0] {
        UiChatItem::UserText { delivery, .. } => *delivery,
        _ => panic!("首条消息应为用户消息"),
    }
}

#[test]
fn send_tool_approval_stop_and_failure_recovery_scenario() {
    let mut state = AiPanelState::default();
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "local-u-run-1".to_owned(),
        text: "检查 nginx".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::Submitted,
    });
    state.begin_run("run-1".to_owned(), Some("conv-1".to_owned()));

    let started = AiAppEvent::RunStarted {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        title: "检查 nginx".to_owned(),
        user_entry_id: "user-entry-1".to_owned(),
    };
    stream.apply_app_event(&started, None, true);
    state.apply_app_event(started);
    match &stream.items()[0] {
        UiChatItem::UserText { id, delivery, .. } => {
            assert_eq!(id, "user-entry-1");
            assert_eq!(*delivery, UserMessageDelivery::Accepted);
        }
        _ => panic!("应为用户消息"),
    }

    stream.apply_app_event(
        &AiAppEvent::RunStateChanged {
            run_id: "run-1".to_owned(),
            conversation_id: "conv-1".to_owned(),
            state: AiRunState::Running,
        },
        None,
        true,
    );
    assert_eq!(started_user_delivery(&stream), UserMessageDelivery::Running);
    stream.apply_app_event(
        &AiAppEvent::TextDelta {
            run_id: "run-1".to_owned(),
            conversation_id: "conv-1".to_owned(),
            delta: "开始检查服务状态。".to_owned(),
        },
        None,
        true,
    );
    assert_eq!(started_user_delivery(&stream), UserMessageDelivery::None);

    let tool_running = AiToolCardDto {
        conversation_id: "conv-1".to_owned(),
        goal_id: None,
        run_id: "run-1".to_owned(),
        call_id: "call-1".to_owned(),
        entry_id: None,
        running: true,
        tool_name: "remote_exec".to_owned(),
        host_label: "web-01".to_owned(),
        risk_label: "只读".to_owned(),
        summary: "uptime".to_owned(),
        output: String::new(),
        ok: true,
        duration_ms: 0,
        diff_preview: None,
        revert_target_path: None,
        revert_backup_path: None,
    };
    stream.apply_app_event(&AiAppEvent::ToolCard(tool_running.clone()), None, true);
    let mut tool_done = tool_running;
    tool_done.running = false;
    tool_done.output = "load 0.2".to_owned();
    tool_done.duration_ms = 120;
    tool_done.entry_id = Some("tool-entry-1".to_owned());
    stream.apply_app_event(&AiAppEvent::ToolCard(tool_done), None, true);
    assert_eq!(
        stream
            .items()
            .iter()
            .filter(|item| matches!(item, UiChatItem::ToolCard { .. }))
            .count(),
        1
    );

    state.apply_app_event(AiAppEvent::ApprovalRequested(approval("run-1")));
    assert_eq!(state.run.pending_approvals.len(), 1);

    let cancelled_run = state.request_current_run_cancel();
    assert_eq!(cancelled_run.as_deref(), Some("run-1"));
    assert_eq!(
        state.current_run().map(|run| run.state.current()),
        Some(AiRunState::Cancelling)
    );

    let finished = AiAppEvent::RunFinished {
        run_id: "run-1".to_owned(),
        conversation_id: "conv-1".to_owned(),
        error: None,
        cancelled: true,
        paused: false,
    };
    stream.apply_app_event(&finished, None, true);
    state.apply_app_event(finished);
    assert!(!state.has_active_run());
    assert!(state.run.pending_approvals.is_empty());
    assert!(state.view.status_cancelled);

    // 失败恢复：下一轮运行失败后必须释放活动运行并保留错误原因。
    state.conversation.active_conversation_id = Some("conv-1".to_owned());
    state.begin_run("run-2".to_owned(), Some("conv-1".to_owned()));
    let started_2 = AiAppEvent::RunStarted {
        run_id: "run-2".to_owned(),
        conversation_id: "conv-1".to_owned(),
        title: "检查 nginx".to_owned(),
        user_entry_id: "user-entry-2".to_owned(),
    };
    stream.apply_app_event(&started_2, None, true);
    state.apply_app_event(started_2);
    let failed = AiAppEvent::RunFinished {
        run_id: "run-2".to_owned(),
        conversation_id: "conv-1".to_owned(),
        error: Some("目标已暂停，请先恢复目标".to_owned()),
        cancelled: false,
        paused: false,
    };
    stream.apply_app_event(&failed, None, true);
    state.apply_app_event(failed);
    assert!(!state.has_active_run());
    assert_eq!(
        state.view.status_error.as_deref(),
        Some("目标已暂停，请先恢复目标")
    );
}

#[test]
fn regenerate_lookup_and_stream_truncate_keep_prior_user_message() {
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "user-1".to_owned(),
        text: "第一个问题".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    });
    stream.push_item(UiChatItem::AssistantText {
        id: "assistant-old".to_owned(),
        text: "旧回答".to_owned(),
        model: None,
        tokens_per_sec: None,
        streaming: false,
        cached_segments: None,
    });
    stream.push_item(UiChatItem::UserText {
        id: "user-2".to_owned(),
        text: "第二个问题".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    });
    stream.push_item(UiChatItem::AssistantText {
        id: "assistant-2".to_owned(),
        text: "第二个回答".to_owned(),
        model: None,
        tokens_per_sec: None,
        streaming: false,
        cached_segments: None,
    });
    assert_eq!(
        stream
            .find_user_before_assistant("assistant-old")
            .as_deref(),
        Some("user-1")
    );
    assert_eq!(
        stream.find_user_before_assistant("assistant-2").as_deref(),
        Some("user-2")
    );
    assert!(stream.truncate_after_item_id("user-1"));
    assert_eq!(stream.item_count(), 1);
}
