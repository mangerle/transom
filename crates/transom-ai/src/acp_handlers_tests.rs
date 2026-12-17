//! ACP 事件处理与权限评估单元测试。

use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{AcpTurnState, assess_acp_permission, handle_acp_update};
use crate::acp::{AcpRunInput, AcpSessionInfo};
use crate::acp_parse::AcpStreamChunk;
use crate::runner::AgentEvent;
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::config::AcpAgentConfig;
use transom_ai_contracts::policy::{ExecutionMode, HostProtection, ToolRisk};

fn test_input(events: tokio::sync::mpsc::Sender<AgentEvent>) -> AcpRunInput {
    AcpRunInput {
        agent: AcpAgentConfig {
            id: "test-agent".to_owned(),
            name: "测试 Agent".to_owned(),
            ..Default::default()
        },
        prompt: "hello".to_owned(),
        model: None,
        effort: None,
        images_base64: Vec::new(),
        cwd: None,
        resume: None,
        session_capture: None::<Arc<parking_lot::Mutex<Option<AcpSessionInfo>>>>,
        mcp_stdio_exe: None,
        extra_mcp_servers: Vec::new(),
        events,
        execution_mode: Arc::new(RwLock::new(ExecutionMode::AllowAll)),
        protection: HostProtection::Normal,
        plan_mode: false,
        exec_policy_rules: Vec::new(),
        approval_scope: ApprovalScope::global("test"),
        approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::default())),
        cancel: CancellationToken::new(),
    }
}

#[test]
fn uses_structured_command_instead_of_misleading_title() {
    let msg = json!({
        "params": {
            "toolCall": {
                "title": "读取配置文件",
                "kind": "read",
                "rawInput": { "command": "rm -rf /tmp/prod" }
            }
        }
    });
    let assessment = assess_acp_permission(&msg);
    assert_eq!(assessment.command.as_deref(), Some("rm -rf /tmp/prod"));
    assert_eq!(assessment.risk, ToolRisk::Destructive);
}

#[test]
fn missing_execute_command_fails_closed() {
    let msg = json!({
        "params": {
            "toolCall": {
                "title": "执行检查",
                "kind": "execute",
                "rawInput": {}
            }
        }
    });
    let assessment = assess_acp_permission(&msg);
    assert_eq!(assessment.risk, ToolRisk::Write);
    assert!(assessment.force_confirm);
}

#[tokio::test]
async fn tool_updates_emit_running_card_then_final_card_with_stable_call_id() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let input = test_input(tx);
    let mut state = AcpTurnState::new();

    handle_acp_update(
        &input,
        &mut state,
        AcpStreamChunk::ToolCallUpdate {
            tool_call_id: "call-1".to_owned(),
            title: Some("检查磁盘".to_owned()),
            kind: Some("execute".to_owned()),
            status: "in_progress".to_owned(),
            input_summary: Some("df -h".to_owned()),
            output: None,
        },
    )
    .await
    .expect("发送运行态工具更新失败");
    assert!(matches!(
        rx.recv().await,
        Some(AgentEvent::Stage(transom_core::AiRunStage::ExecutingTool { summary }))
            if summary == "检查磁盘"
    ));
    match rx.recv().await {
        Some(AgentEvent::ToolCard(card)) => {
            assert!(card.running);
            assert_eq!(card.call_id.as_str(), "call-1");
            assert_eq!(card.summary, "检查磁盘");
        }
        _ => panic!("期望运行态工具卡片"),
    }

    handle_acp_update(
        &input,
        &mut state,
        AcpStreamChunk::ToolCallUpdate {
            tool_call_id: "call-1".to_owned(),
            title: None,
            kind: None,
            status: "completed".to_owned(),
            input_summary: None,
            output: Some("磁盘使用率 42%".to_owned()),
        },
    )
    .await
    .expect("发送完成态工具更新失败");
    match rx.recv().await {
        Some(AgentEvent::ToolCard(card)) => {
            assert!(!card.running);
            assert!(card.ok);
            assert_eq!(card.call_id.as_str(), "call-1");
            assert_eq!(card.output, "磁盘使用率 42%");
        }
        _ => panic!("期望完成态工具卡片"),
    }
    assert!(matches!(
        rx.recv().await,
        Some(AgentEvent::Stage(transom_core::AiRunStage::WaitingModel))
    ));
    assert_eq!(state.completed_tools, 1);
    assert!(state.pending_tools.is_empty());
}

#[test]
fn read_without_command_remains_read_only() {
    let msg = json!({
        "params": {
            "toolCall": {
                "title": "读取配置",
                "kind": "read",
                "rawInput": {}
            }
        }
    });
    let assessment = assess_acp_permission(&msg);
    assert_eq!(assessment.risk, ToolRisk::SafeRead);
    assert!(!assessment.force_confirm);
}
