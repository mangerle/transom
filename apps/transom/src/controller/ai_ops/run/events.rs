//! AI 运行期 UI 事件发送与增量合并。

use transom_core::{AiAppEvent, AiRunStage, AiRunState, AppEvent};

use super::PumpContext;

pub(super) async fn flush_deltas(
    ctx: &PumpContext,
    text_buf: &mut String,
    reasoning_buf: &mut String,
) {
    if !reasoning_buf.is_empty() {
        let delta = std::mem::take(reasoning_buf);
        emit_ui_event(
            ctx,
            AiAppEvent::ReasoningDelta {
                run_id: ctx.run_id.clone(),
                conversation_id: ctx.conversation_id.clone(),
                delta,
            },
            "发送 AI 推理增量事件",
        )
        .await;
    }
    if !text_buf.is_empty() {
        let delta = std::mem::take(text_buf);
        emit_ui_event(
            ctx,
            AiAppEvent::TextDelta {
                run_id: ctx.run_id.clone(),
                conversation_id: ctx.conversation_id.clone(),
                delta,
            },
            "发送 AI 文本增量事件",
        )
        .await;
    }
}

pub(super) async fn emit_ui_event(ctx: &PumpContext, event: AiAppEvent, operation: &str) {
    if let Err(err) = ctx.event_tx.send_async(AppEvent::Ai(Box::new(event))).await {
        log::warn!("{operation}失败: {err}");
    }
}

/// 发送当前运行状态事件。
pub(super) async fn emit_run_state(ctx: &PumpContext, state: AiRunState, operation: &str) {
    emit_ui_event(
        ctx,
        AiAppEvent::RunStateChanged {
            run_id: ctx.run_id.clone(),
            conversation_id: ctx.conversation_id.clone(),
            state,
        },
        operation,
    )
    .await;
}

/// 校验并迁移运行状态，成功变化时同步推送给界面。
pub(super) async fn transition_run_state(ctx: &mut PumpContext, next: AiRunState, operation: &str) {
    match ctx.state_machine.transition(next) {
        Ok(true) => emit_run_state(ctx, next, operation).await,
        Ok(false) => {}
        Err(err) => log::warn!("忽略非法 AI 运行状态迁移: {err}"),
    }
}

/// 活动事件到达时确保运行已进入执行态。
pub(super) async fn mark_run_running(ctx: &mut PumpContext, operation: &str) {
    match ctx.state_machine.mark_running() {
        Ok(Some(state)) => emit_run_state(ctx, state, operation).await,
        Ok(None) => {}
        Err(err) => log::warn!("忽略非法 AI 运行执行状态迁移: {err}"),
    }
}

/// 将细粒度活动阶段同步为粗粒度运行状态。
pub(super) async fn apply_stage_run_state(
    ctx: &mut PumpContext,
    stage: &AiRunStage,
    operation: &str,
) {
    match ctx.state_machine.apply_stage(stage) {
        Ok(Some(state)) => emit_run_state(ctx, state, operation).await,
        Ok(None) => {}
        Err(err) => log::warn!("忽略非法 AI 运行阶段状态迁移: {err}"),
    }
}
