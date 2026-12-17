//! 运行阶段事件发送辅助。
//!
//! 设计原理（Why）：内置 Agent 与 ACP 适配器都需要在热路径上报阶段变化。
//! 使用非阻塞 `try_send` 避免阶段提示反而阻塞模型流或工具调度；事件通道满
//! 或关闭时仅记录告警，由真实业务错误链路决定是否终止运行。

use tokio::sync::mpsc;
use transom_core::AiRunStage;

use crate::runner::AgentEvent;

/// 非阻塞发送阶段事件；通道已满或关闭时记录告警。
pub(crate) fn try_emit_stage(events: &mpsc::Sender<AgentEvent>, stage: AiRunStage) {
    if let Err(error) = events.try_send(AgentEvent::Stage(stage)) {
        log::warn!("发送 AI 运行阶段事件失败，原因: {error}");
    }
}
