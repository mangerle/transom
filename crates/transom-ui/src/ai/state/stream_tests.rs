//! 消息流投影模型单元测试。

use std::collections::HashSet;

use transom_core::{AiAppEvent, AiToolCardDto};

use super::MessageStreamModel;
use crate::ai::state_types::{UiChatItem, UserMessageDelivery};

fn tool_card_dto(call_id: &str, output: &str) -> AiToolCardDto {
    AiToolCardDto {
        goal_id: None,
        conversation_id: "c1".to_owned(),
        run_id: String::new(),
        call_id: call_id.to_owned(),
        entry_id: None,
        running: true,
        tool_name: "remote_exec".to_owned(),
        host_label: "web-01".to_owned(),
        risk_label: "只读".to_owned(),
        summary: "uptime".to_owned(),
        output: output.to_owned(),
        ok: true,
        duration_ms: 300,
        diff_preview: None,
        revert_target_path: None,
        revert_backup_path: None,
    }
}

#[test]
fn tool_card_index_is_rebuilt_after_structural_removal() {
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "user-1".to_owned(),
        text: "历史问题".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    });
    let first = tool_card_dto("call-1", "旧输出");
    stream.push_tool_card(&first);
    stream.push_item(UiChatItem::AuditNotice {
        id: "audit-1".to_owned(),
        approved: true,
        label: "审批通过".to_owned(),
        host_label: "web-01".to_owned(),
    });

    stream.remove_item_by_id("user-1");
    stream.push_tool_card(&tool_card_dto("call-1", "新输出"));

    assert_eq!(stream.tool_card_indices.get("call-1"), Some(&0));
    assert!(matches!(
        stream.items().first(),
        Some(UiChatItem::ToolCard { output, .. }) if output == "新输出"
    ));
    assert_eq!(
        stream
            .items()
            .iter()
            .filter(|item| matches!(item, UiChatItem::ToolCard { .. }))
            .count(),
        1
    );
}

#[test]
fn finalized_turn_uses_durable_entry_ids_for_live_projection() {
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "local-u-run-1".to_owned(),
        text: "测试提问".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    });
    stream.apply_app_event(
        &AiAppEvent::RunStarted {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            title: "测试".to_owned(),
            user_entry_id: "user-entry-1".to_owned(),
        },
        None,
        true,
    );
    stream.apply_app_event(
        &AiAppEvent::ReasoningDelta {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            delta: "先分析".to_owned(),
        },
        None,
        true,
    );
    stream.apply_app_event(
        &AiAppEvent::TextDelta {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            delta: "结论".to_owned(),
        },
        None,
        true,
    );
    stream.apply_app_event(
        &AiAppEvent::TurnEnd {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            reasoning: "先分析".to_owned(),
            text: "结论".to_owned(),
            reasoning_entry_id: Some("reason-entry-1".to_owned()),
            text_entry_id: Some("text-entry-1".to_owned()),
            tokens_per_sec: None,
            metrics: Default::default(),
        },
        None,
        true,
    );
    let ids: Vec<&str> = stream
        .items()
        .iter()
        .map(|item| match item {
            UiChatItem::UserText { id, .. }
            | UiChatItem::Reasoning { id, .. }
            | UiChatItem::AssistantText { id, .. }
            | UiChatItem::ToolCard { id, .. }
            | UiChatItem::AuditNotice { id, .. } => id.as_str(),
        })
        .collect();
    assert_eq!(ids, ["user-entry-1", "reason-entry-1", "text-entry-1"]);
}

#[test]
fn tool_card_adopts_durable_entry_id_and_migrates_expanded_state() {
    let mut stream = MessageStreamModel::default();
    stream.apply_app_event(
        &AiAppEvent::RunStarted {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            title: "测试".to_owned(),
            user_entry_id: "user-entry-1".to_owned(),
        },
        None,
        true,
    );
    let running = tool_card_dto("call-1", "运行中");
    stream.apply_app_event(&AiAppEvent::ToolCard(running), None, true);
    stream.toggle_expanded("tool-call-call-1".to_owned());
    assert!(stream.expanded_cards().contains("tool-call-call-1"));

    let mut completed = tool_card_dto("call-1", "完成");
    completed.running = false;
    completed.entry_id = Some("tool-entry-1".to_owned());
    stream.apply_app_event(&AiAppEvent::ToolCard(completed), None, true);

    assert!(matches!(
        stream.items().last(),
        Some(UiChatItem::ToolCard { id, .. }) if id == "tool-entry-1"
    ));
    assert!(stream.expanded_cards().contains("tool-entry-1"));
    assert!(!stream.expanded_cards().contains("tool-call-call-1"));
}

#[test]
fn replace_items_filters_stale_expanded_keys() {
    let mut stream = MessageStreamModel::default();
    let items = vec![UiChatItem::UserText {
        id: "user-1".to_owned(),
        text: "历史问题".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    }];
    let expanded = HashSet::from([
        "user-1".to_owned(),
        "full-out-user-1".to_owned(),
        "work-group-user-1".to_owned(),
        "other-conversation-card".to_owned(),
    ]);
    stream.replace_items_with_expanded(items, expanded);
    assert!(stream.expanded_cards().contains("user-1"));
    assert!(stream.expanded_cards().contains("full-out-user-1"));
    assert!(stream.expanded_cards().contains("work-group-user-1"));
    assert!(!stream.expanded_cards().contains("other-conversation-card"));
}

#[test]
fn streaming_assistant_text_does_not_duplicate_markdown_cache_work() {
    let mut stream = MessageStreamModel::default();
    stream.apply_streaming_delta(false, "正在输出");

    match stream.items().last() {
        Some(UiChatItem::AssistantText {
            cached_segments,
            streaming,
            ..
        }) => {
            assert!(*streaming);
            assert!(cached_segments.is_none());
        }
        _ => panic!("期望为流式 AssistantText"),
    }
}

#[test]
fn user_message_delivery_lifecycle_clears_on_first_token() {
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "local-u-run-1".to_owned(),
        text: "检查服务".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::Submitted,
    });
    stream.apply_app_event(
        &AiAppEvent::RunStarted {
            run_id: "run-1".to_owned(),
            conversation_id: "c1".to_owned(),
            title: "排查".to_owned(),
            user_entry_id: "user-entry-1".to_owned(),
        },
        None,
        true,
    );
    match &stream.items()[0] {
        UiChatItem::UserText { id, delivery, .. } => {
            assert_eq!(id, "user-entry-1");
            assert_eq!(*delivery, UserMessageDelivery::Accepted);
        }
        _ => panic!("期望为用户消息"),
    }
    assert!(stream.apply_streaming_delta(false, "首字"));
    match &stream.items()[0] {
        UiChatItem::UserText { delivery, .. } => {
            assert_eq!(*delivery, UserMessageDelivery::None);
        }
        _ => panic!("期望为用户消息"),
    }
    assert!(!stream.apply_streaming_delta(false, "后续"));
}

#[test]
fn delivery_advances_from_accepted_to_running_and_unknown_override() {
    let mut stream = MessageStreamModel::default();
    stream.push_item(UiChatItem::UserText {
        id: "local-u-run-2".to_owned(),
        text: "巡检".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::Submitted,
    });
    stream.apply_app_event(
        &AiAppEvent::RunStarted {
            run_id: "run-2".to_owned(),
            conversation_id: "c1".to_owned(),
            title: "巡检".to_owned(),
            user_entry_id: "entry-2".to_owned(),
        },
        None,
        true,
    );
    assert!(matches!(
        &stream.items()[0],
        UiChatItem::UserText { delivery, .. } if *delivery == UserMessageDelivery::Accepted
    ));
    stream.apply_app_event(
        &AiAppEvent::RunStateChanged {
            run_id: "run-2".to_owned(),
            conversation_id: "c1".to_owned(),
            state: transom_core::AiRunState::Running,
        },
        None,
        true,
    );
    assert!(matches!(
        &stream.items()[0],
        UiChatItem::UserText { delivery, .. } if *delivery == UserMessageDelivery::Running
    ));
    assert!(stream.set_user_delivery("entry-2", UserMessageDelivery::Unknown));
    assert!(!stream.set_user_delivery("entry-2", UserMessageDelivery::Unknown));
}

#[test]
fn truncate_after_user_and_prepend_older_items_keep_stable_ids() {
    let mut model = super::MessageStreamModel::default();
    model.push_item(super::UiChatItem::UserText {
        id: "u1".to_owned(),
        text: "问题".to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: super::UserMessageDelivery::None,
    });
    model.push_item(super::UiChatItem::AssistantText {
        id: "a1".to_owned(),
        text: "旧回答".to_owned(),
        model: None,
        tokens_per_sec: None,
        streaming: false,
        cached_segments: None,
    });
    assert!(model.truncate_after_item_id("u1"));
    assert_eq!(model.item_count(), 1);
    assert!(!model.truncate_after_item_id("missing"));

    model.prepend_items(vec![super::UiChatItem::Reasoning {
        id: "early".to_owned(),
        text: "更早内容".to_owned(),
        streaming: false,
    }]);
    assert_eq!(model.item_count(), 2);
    assert!(matches!(
        model.items().first(),
        Some(super::UiChatItem::Reasoning { id, .. }) if id == "early"
    ));
    model.ensure_expanded("work-group-1");
    assert!(model.expanded_cards().contains("work-group-1"));
}

#[test]
fn branch_switch_filters_foreign_expanded_keys_and_keeps_shared_prefix() {
    let mut model = MessageStreamModel::default();
    model.replace_items_with_expanded(
        vec![
            UiChatItem::UserText {
                id: "u1".to_owned(),
                text: "问题".to_owned(),
                images: Vec::new(),
                timestamp: None,
                delivery: UserMessageDelivery::None,
            },
            UiChatItem::AssistantText {
                id: "a-new".to_owned(),
                text: "新分支回答".to_owned(),
                model: None,
                tokens_per_sec: None,
                streaming: false,
                cached_segments: None,
            },
        ],
        HashSet::from([
            "u1".to_owned(),
            "work-group-u1".to_owned(),
            "a-old".to_owned(),
            "full-out-a-old".to_owned(),
        ]),
    );
    assert!(model.expanded_cards().contains("u1"));
    assert!(model.expanded_cards().contains("work-group-u1"));
    assert!(!model.expanded_cards().contains("a-old"));
    assert!(!model.expanded_cards().contains("full-out-a-old"));
    model.ensure_expanded("a-new");
    model.prepend_items(vec![UiChatItem::Reasoning {
        id: "older".to_owned(),
        text: "更早推理".to_owned(),
        streaming: false,
    }]);
    assert!(model.expanded_cards().contains("a-new"));
    assert_eq!(model.item_count(), 3);
}
