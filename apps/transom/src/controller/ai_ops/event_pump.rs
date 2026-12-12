//! 主 Agent 与子 Agent 共用的统一有序事件泵。
//!
//! 设计原理（Why）：
//! - 文本增量、工具卡片、计划与运行收尾共用一条有界事件流，跨类别顺序由发送端等待背压保证；
//! - 50ms 节流仅合并高频文本，不改变最终工具记录与轮次终态的先后关系；
//! - runner 完成后再等待事件通道关闭，确保已成功发送的事件全部消费完毕。

use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures::FutureExt as _;
use tokio::sync::mpsc;
use transom_ai::{AgentEvent, AiError};

/// 事件泵观察到的运行失败类型。
#[derive(Debug)]
pub(super) enum RunFailure {
    /// Agent 运行时返回了强类型领域错误。
    Agent(AiError),
    /// 运行任务 panic 或被运行时强制终止。
    Panicked(String),
}

impl fmt::Display for RunFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(error) => write!(formatter, "{error}"),
            Self::Panicked(reason) => formatter.write_str(reason),
        }
    }
}

/// 与事件泵共同受父级任务生命周期约束的 Agent 执行 Future。
pub(super) type AgentFuture = Pin<Box<dyn Future<Output = Result<(), AiError>> + Send + 'static>>;

/// 统一事件泵的消费回调契约。
#[async_trait]
pub(super) trait AgentPumpSink: Send {
    /// 定期节流刷盘回调（例如主 Agent 每 50ms 合并推送流式文本增量）。
    async fn on_tick(&mut self) {}

    /// 消费来自运行时的有序事件。
    async fn on_event(&mut self, event: AgentEvent);
}

/// 驱动 Agent 运行任务并消费有序事件，返回最终错误摘要（若失败）。
pub(super) async fn drive_agent_pump<S: AgentPumpSink>(
    mut runner_future: Option<AgentFuture>,
    mut event_rx: mpsc::Receiver<AgentEvent>,
    tick_interval: Option<Duration>,
    runner_panic_prefix: &str,
    sink: &mut S,
) -> Option<RunFailure> {
    let mut flush_tick = tick_interval.map(|duration| {
        let mut interval = tokio::time::interval(duration);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval
    });

    let mut runner_done = runner_future.is_none();
    let mut events_closed = false;
    let mut runner_failure: Option<RunFailure> = None;

    loop {
        if runner_done && events_closed {
            break;
        }
        tokio::select! {
            _ = async {
                if let Some(tick) = flush_tick.as_mut() {
                    tick.tick().await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if flush_tick.is_some() => {
                sink.on_tick().await;
            }
            maybe_event = event_rx.recv(), if !events_closed => {
                match maybe_event {
                    Some(event) => sink.on_event(event).await,
                    None => events_closed = true,
                }
            }
            result = async {
                if let Some(future) = runner_future.as_mut() {
                    AssertUnwindSafe(future).catch_unwind().await
                } else {
                    std::future::pending().await
                }
            }, if !runner_done => {
                runner_done = true;
                runner_future = None;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => runner_failure = Some(RunFailure::Agent(err)),
                    Err(payload) => {
                        runner_failure = Some(RunFailure::Panicked(format!(
                            "{runner_panic_prefix}: {}",
                            super::panic_payload(payload.as_ref())
                        )));
                    }
                }
            }
        }
    }

    sink.on_tick().await;
    runner_failure
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::sync::mpsc;
    use transom_ai::{AgentEvent, ToolExecutionCard, TurnOutput};

    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{AgentPumpSink, RunFailure, drive_agent_pump};

    struct OrderSink {
        kinds: Vec<&'static str>,
    }

    #[async_trait]
    impl AgentPumpSink for OrderSink {
        async fn on_event(&mut self, event: AgentEvent) {
            self.kinds.push(match event {
                AgentEvent::ToolCard(_) => "tool",
                AgentEvent::TurnEnd(_) => "turn",
                _ => "other",
            });
        }
    }

    #[tokio::test]
    async fn preserves_tool_card_before_turn_end_on_one_stream() {
        let (tx, rx) = mpsc::channel(8);
        tx.send(AgentEvent::ToolCard(ToolExecutionCard::default()))
            .await
            .expect("发送工具卡片失败");
        tx.send(AgentEvent::TurnEnd(TurnOutput::default()))
            .await
            .expect("发送轮次终态失败");
        drop(tx);

        let mut sink = OrderSink { kinds: Vec::new() };
        let error = drive_agent_pump(None, rx, None, "runner", &mut sink).await;
        assert!(error.is_none());
        assert_eq!(sink.kinds, ["tool", "turn"]);
    }

    #[tokio::test]
    async fn preserves_typed_cancelled_failure() {
        let (tx, rx) = mpsc::channel(1);
        drop(tx);
        let runner = Box::pin(async { Err(transom_ai::AiError::Cancelled) });
        let mut sink = OrderSink { kinds: Vec::new() };
        let failure = drive_agent_pump(Some(runner), rx, None, "runner", &mut sink).await;
        assert!(matches!(
            failure,
            Some(RunFailure::Agent(transom_ai::AiError::Cancelled))
        ));
    }
    #[tokio::test]
    async fn converts_runner_panic_into_typed_failure() {
        let (tx, rx) = mpsc::channel(1);
        drop(tx);
        let runner = Box::pin(async {
            panic!("测试运行器 panic");
            #[allow(unreachable_code)]
            Err(transom_ai::AiError::Cancelled)
        });
        let mut sink = OrderSink { kinds: Vec::new() };
        let failure = drive_agent_pump(Some(runner), rx, None, "runner", &mut sink).await;
        assert!(matches!(failure, Some(RunFailure::Panicked(_))));
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[tokio::test]
    async fn aborting_pump_drops_runner_future() {
        let (tx, rx) = mpsc::channel(1);
        let dropped = Arc::new(AtomicBool::new(false));
        let runner_dropped = dropped.clone();
        let runner = Box::pin(async move {
            let _guard = DropFlag(runner_dropped);
            std::future::pending::<Result<(), transom_ai::AiError>>().await
        });
        let mut sink = OrderSink { kinds: Vec::new() };

        let result = tokio::time::timeout(
            std::time::Duration::from_millis(10),
            drive_agent_pump(Some(runner), rx, None, "runner", &mut sink),
        )
        .await;
        assert!(result.is_err());
        assert!(dropped.load(Ordering::Acquire));
        drop(tx);
    }
}
