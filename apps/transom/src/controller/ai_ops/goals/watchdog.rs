//! 会话目标预算守护任务：周期检查活跃目标的最大时长/轮次上限并自动停止。

use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use transom_core::AiAppEvent;

use super::state::now_epoch_ms;
use crate::controller::ai_ops::send_ai_event;
use crate::controller::state::{ControllerCtx, ControllerState};

/// 目标预算检查周期（毫秒级精度满足长任务管理，不造成热点轮询负担）。
const GOAL_WATCHDOG_INTERVAL: Duration = Duration::from_millis(250);

/// 启动会话目标预算守护任务，句柄纳入 [`AiControlState`] 统一停机回收。
pub(in crate::controller) fn spawn_goal_watchdog(ctx: &ControllerCtx, state: &mut ControllerState) {
    let goals = ctx.goals.clone();
    let run_resources = state.ai.run_resources.clone();
    let event_tx = ctx.event_tx.clone();
    let cancel = state.ai.goal_watchdog_cancel.clone();
    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(GOAL_WATCHDOG_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {
                    match goals.expire_due_goals(now_epoch_ms()).await {
                        Ok(expired) => {
                            for run_id in expired.cancel_run_ids {
                                run_resources.cancel_run(&run_id);
                            }
                            for goal in expired.goals {
                                send_ai_event(
                                    &event_tx,
                                    AiAppEvent::GoalUpdated {
                                        conversation_id: goal.conversation_id.clone(),
                                        goal: Some(goal),
                                    },
                                    "目标预算到期自动停止通知",
                                )
                                .await;
                            }
                        }
                        Err(error) => {
                            log::warn!("检查会话目标预算上限失败: {error}");
                        }
                    }
                }
            }
        }
    });
    state.ai.goal_watchdog = Some(handle);
}

/// 停机时取消并限时等待目标守护任务退出，避免遗留后台任务。
pub(in crate::controller) async fn stop_goal_watchdog(
    cancel: &CancellationToken,
    handle: &mut Option<JoinHandle<()>>,
) {
    cancel.cancel();
    if let Some(handle) = handle.take()
        && tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .is_err()
    {
        log::warn!("等待会话目标预算守护任务退出超过 1 秒");
    }
}
