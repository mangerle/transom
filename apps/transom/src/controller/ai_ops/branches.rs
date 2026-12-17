//! 会话分支切换与分叉命令处理。
//!
//! 设计原理（Why）：分支存储操作在阻塞线程池执行，完成后统一以事件回传结果；
//! 界面根据事件刷新会话索引并切换分支，不直接依赖控制器内部状态。

use transom_core::{AiAppEvent, AiCommand};

use super::send_ai_event;
use crate::controller::state::ControllerCtx;

/// 处理分支切换与分叉命令。
pub(in crate::controller) async fn handle_branch_command(ctx: &ControllerCtx, cmd: AiCommand) {
    match cmd {
        AiCommand::SwitchConversationBranch {
            conversation_id,
            leaf_entry_id,
        } => {
            let store = ctx.ai_store.clone();
            let cid = conversation_id.clone();
            let leaf = leaf_entry_id.clone();
            let result =
                tokio::task::spawn_blocking(move || store.switch_conversation_branch(&cid, &leaf))
                    .await
                    .map_err(|err| format!("切换会话分支任务异常结束: {err}"))
                    .and_then(|res| res.map_err(|err| err.to_string()));
            let error = result.err();
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::ConversationBranchSwitched {
                    conversation_id,
                    leaf_entry_id,
                    error,
                },
                "会话分支切换结果",
            )
            .await;
        }
        AiCommand::ForkConversation {
            conversation_id,
            entry_id,
        } => {
            let store = ctx.ai_store.clone();
            let source = conversation_id.clone();
            let result =
                tokio::task::spawn_blocking(move || store.fork_conversation(&source, &entry_id))
                    .await
                    .map_err(|err| format!("分叉会话任务异常结束: {err}"))
                    .and_then(|res| res.map_err(|err| err.to_string()));
            match result {
                Ok(summary) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ConversationForked {
                            source_conversation_id: conversation_id,
                            new_conversation_id: summary.id,
                            title: summary.title,
                        },
                        "会话分叉成功通知",
                    )
                    .await;
                }
                Err(error) => {
                    send_ai_event(
                        &ctx.event_tx,
                        AiAppEvent::ConversationForkFailed {
                            conversation_id,
                            error,
                        },
                        "会话分叉失败通知",
                    )
                    .await;
                }
            }
        }
        _ => {}
    }
}
