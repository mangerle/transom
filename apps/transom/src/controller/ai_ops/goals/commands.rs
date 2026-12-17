//! 会话目标用户命令处理：读写目标、控制生命周期与维护关联项。

use transom_core::{AiAppEvent, AiCommand, AiGoal};

use super::state::{GoalMutation, now_epoch_ms};
use crate::controller::ai_ops::send_ai_event;
use crate::controller::state::{ControllerCtx, ControllerState};

/// 处理会话目标相关命令并推送目标快照或失败原因。
pub(in crate::controller) async fn handle_goal_command(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    cmd: AiCommand,
) {
    match cmd {
        AiCommand::LoadGoals { request_id } => {
            let (goals, error) = ctx.goals.snapshot().await;
            send_ai_event(
                &ctx.event_tx,
                AiAppEvent::GoalsLoaded {
                    request_id,
                    goals,
                    error,
                },
                "会话目标快照",
            )
            .await;
        }
        AiCommand::CreateGoal {
            conversation_id,
            draft,
        } => {
            let now = now_epoch_ms();
            let result = ctx.goals.create(&conversation_id, &draft, now).await;
            match result {
                Ok(goal) => {
                    emit_goal_updated(ctx, &conversation_id, Some(goal)).await;
                }
                Err(error) => {
                    emit_goal_failed(ctx, Some(conversation_id), error).await;
                }
            }
        }
        AiCommand::UpdateGoal {
            conversation_id,
            draft,
        } => {
            let result = ctx
                .goals
                .update(&conversation_id, &draft, now_epoch_ms())
                .await;
            finish_mutation(state, ctx, &conversation_id, result).await;
        }
        AiCommand::PauseGoal { conversation_id } => {
            let result = ctx.goals.pause(&conversation_id, now_epoch_ms()).await;
            finish_mutation(state, ctx, &conversation_id, result).await;
        }
        AiCommand::ResumeGoal { conversation_id } => {
            let result = ctx.goals.resume(&conversation_id, now_epoch_ms()).await;
            finish_mutation(state, ctx, &conversation_id, result).await;
        }
        AiCommand::CompleteGoal { conversation_id } => {
            let result = ctx.goals.complete(&conversation_id, now_epoch_ms()).await;
            finish_mutation(state, ctx, &conversation_id, result).await;
        }
        AiCommand::StopGoal { conversation_id } => {
            let result = ctx.goals.stop(&conversation_id, now_epoch_ms()).await;
            finish_mutation(state, ctx, &conversation_id, result).await;
        }
        AiCommand::ClearGoal { conversation_id } => match ctx.goals.clear(&conversation_id).await {
            Ok(goal) => emit_goal_updated(ctx, &conversation_id, goal).await,
            Err(error) => emit_goal_failed(ctx, Some(conversation_id), error).await,
        },
        AiCommand::LinkGoalItem {
            conversation_id,
            kind,
            id,
            title,
        } => {
            let result = ctx
                .goals
                .link_item(&conversation_id, kind, &id, &title, now_epoch_ms())
                .await;
            match result {
                Ok(goal) => emit_goal_updated(ctx, &conversation_id, Some(goal)).await,
                Err(error) => emit_goal_failed(ctx, Some(conversation_id), error).await,
            }
        }
        AiCommand::UnlinkGoalItem {
            conversation_id,
            id,
        } => {
            let result = ctx
                .goals
                .unlink_item(&conversation_id, &id, now_epoch_ms())
                .await;
            match result {
                Ok(goal) => emit_goal_updated(ctx, &conversation_id, Some(goal)).await,
                Err(error) => emit_goal_failed(ctx, Some(conversation_id), error).await,
            }
        }
        _ => {}
    }
}

async fn finish_mutation(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    conversation_id: &str,
    result: Result<GoalMutation, String>,
) {
    match result {
        Ok(mutation) => {
            for run_id in mutation.cancel_run_ids {
                state.ai.run_resources.cancel_run(&run_id);
            }
            emit_goal_updated(ctx, conversation_id, mutation.goal).await;
        }
        Err(error) => emit_goal_failed(ctx, Some(conversation_id.to_owned()), error).await,
    }
}

async fn emit_goal_updated(ctx: &ControllerCtx, conversation_id: &str, goal: Option<AiGoal>) {
    send_ai_event(
        &ctx.event_tx,
        AiAppEvent::GoalUpdated {
            conversation_id: conversation_id.to_owned(),
            goal,
        },
        "会话目标更新通知",
    )
    .await;
}

async fn emit_goal_failed(ctx: &ControllerCtx, conversation_id: Option<String>, error: String) {
    send_ai_event(
        &ctx.event_tx,
        AiAppEvent::GoalActionFailed {
            conversation_id,
            error,
        },
        "会话目标操作失败通知",
    )
    .await;
}

/// 会话删除时调用：清理目标状态与持久化记录（忽略目标不存在的情况）。
pub(in crate::controller) async fn purge_conversation_goal(
    ctx: &ControllerCtx,
    conversation_id: &str,
) {
    if let Err(error) = ctx.goals.clear(conversation_id).await {
        log::warn!("清理已删除会话的目标失败（{conversation_id}）: {error}");
    }
}
