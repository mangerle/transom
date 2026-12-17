//! 托管任务事件的有界、有序分发器。
//!
//! 设计原理（Why）：托管任务的状态迁移与流式输出原本共享一条事件通道，
//! 通道满时每个事件都会派生一个等待任务，既可能产生无界任务，也会让
//! 开始、输出、结束事件乱序。这里把托管任务事件先写入单一有界队列，再由
//! 一个长生命周期分发器串行转发：状态事件等待事件总线反压，流式输出允许
//! 合并或淘汰，任何时刻待处理事件数量都有硬上限。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use tokio::sync::OwnedSemaphorePermit;
use transom_core::{AiAppEvent, AppEvent};

/// 同一任务相邻流式输出合并后的最大字节数。
const MAX_COALESCED_OUTPUT_BYTES: usize = 16 * 1024;

/// 托管任务事件入队失败原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EventEnqueueError {
    /// 分发器已经进入停机流程，不再接收新事件。
    Closed,
    /// 状态事件已经占满预留容量，说明任务生命周期许可与队列容量不一致。
    CapacityExhausted,
}

enum QueuedTaskEvent {
    State {
        event: Box<AppEvent>,
        /// 结束事件随带任务槽位许可，确保事件真正转发后才释放并发配额。
        completion_permit: Option<OwnedSemaphorePermit>,
    },
    Output {
        task_id: String,
        chunk: String,
    },
}

struct EventQueue {
    events: VecDeque<QueuedTaskEvent>,
    state_events: usize,
    output_events: usize,
    max_state_events: usize,
    max_output_events: usize,
}

impl EventQueue {
    fn new(max_state_events: usize, max_output_events: usize) -> Self {
        let capacity = max_state_events.saturating_add(max_output_events);
        Self {
            events: VecDeque::with_capacity(capacity),
            state_events: 0,
            output_events: 0,
            max_state_events,
            max_output_events,
        }
    }

    fn push_state(
        &mut self,
        event: Box<AppEvent>,
        completion_permit: Option<OwnedSemaphorePermit>,
    ) {
        self.events.push_back(QueuedTaskEvent::State {
            event,
            completion_permit,
        });
        self.state_events = self.state_events.saturating_add(1);
    }

    fn push_output(&mut self, task_id: String, chunk: String) {
        self.events
            .push_back(QueuedTaskEvent::Output { task_id, chunk });
        self.output_events = self.output_events.saturating_add(1);
    }

    fn pop_front(&mut self) -> Option<QueuedTaskEvent> {
        let event = self.events.pop_front()?;
        match event {
            QueuedTaskEvent::State { .. } => {
                self.state_events = self.state_events.saturating_sub(1);
            }
            QueuedTaskEvent::Output { .. } => {
                self.output_events = self.output_events.saturating_sub(1);
            }
        }
        Some(event)
    }

    fn evict_oldest_output(&mut self) -> bool {
        let Some(index) = self
            .events
            .iter()
            .position(|event| matches!(event, QueuedTaskEvent::Output { .. }))
        else {
            return false;
        };
        self.events.remove(index);
        self.output_events = self.output_events.saturating_sub(1);
        true
    }
}

/// 单一托管任务事件分发器。
pub(super) struct ManagedTaskEventDispatcher {
    queue: Arc<Mutex<EventQueue>>,
    wake_tx: flume::Sender<()>,
    closed: Arc<AtomicBool>,
}

impl ManagedTaskEventDispatcher {
    /// 创建分发器及供其长生命周期任务监听的唤醒通道。
    pub(super) fn new(
        event_tx: flume::Sender<AppEvent>,
        max_state_events: usize,
        max_output_events: usize,
    ) -> (Self, flume::Receiver<()>, EventDispatcherTask) {
        let (wake_tx, wake_rx) = flume::bounded(1);
        let queue = Arc::new(Mutex::new(EventQueue::new(
            max_state_events.max(1),
            max_output_events.max(1),
        )));
        let closed = Arc::new(AtomicBool::new(false));
        (
            Self {
                queue: queue.clone(),
                wake_tx,
                closed: closed.clone(),
            },
            wake_rx,
            EventDispatcherTask {
                event_tx,
                queue,
                closed,
            },
        )
    }

    /// 写入必须保序的状态事件。
    pub(super) fn enqueue_state(
        &self,
        event: AppEvent,
        completion_permit: Option<OwnedSemaphorePermit>,
    ) -> Result<(), EventEnqueueError> {
        let mut queue = self.queue.lock();
        if self.closed.load(Ordering::Acquire) {
            return Err(EventEnqueueError::Closed);
        }
        if queue.state_events >= queue.max_state_events {
            return Err(EventEnqueueError::CapacityExhausted);
        }
        let max_total = queue
            .max_state_events
            .saturating_add(queue.max_output_events);
        if queue.events.len() >= max_total && !queue.evict_oldest_output() {
            return Err(EventEnqueueError::CapacityExhausted);
        }
        queue.push_state(Box::new(event), completion_permit);
        drop(queue);
        self.wake();
        Ok(())
    }

    /// 写入可合并、可丢弃的流式输出。
    pub(super) fn enqueue_output(&self, task_id: &str, chunk: String) {
        if chunk.is_empty() {
            return;
        }
        let mut queue = self.queue.lock();
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Some(QueuedTaskEvent::Output {
            task_id: queued_id,
            chunk: existing,
        }) = queue.events.back_mut()
            && queued_id == task_id
            && existing.len().saturating_add(chunk.len()) <= MAX_COALESCED_OUTPUT_BYTES
        {
            existing.push_str(&chunk);
            drop(queue);
            self.wake();
            return;
        }

        let max_total = queue
            .max_state_events
            .saturating_add(queue.max_output_events);
        if queue.output_events >= queue.max_output_events || queue.events.len() >= max_total {
            let _ = queue.evict_oldest_output();
        }
        if queue.events.len() < max_total {
            queue.push_output(task_id.to_owned(), chunk);
            drop(queue);
            self.wake();
        } else {
            log::trace!("AI 托管任务输出队列已满，丢弃实时输出分片");
        }
    }

    /// 停止接收新事件，并唤醒分发器排空现有事件后退出。
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake();
    }

    #[cfg(test)]
    fn pending_len(&self) -> usize {
        self.queue.lock().events.len()
    }

    fn wake(&self) {
        match self.wake_tx.try_send(()) {
            Ok(()) | Err(flume::TrySendError::Full(())) => {}
            Err(flume::TrySendError::Disconnected(())) => {
                log::trace!("AI 托管任务事件分发器已退出，丢弃唤醒通知");
            }
        }
    }
}

/// 分发器本体；由注册表持有 JoinHandle，避免形成脱管任务。
pub(super) struct EventDispatcherTask {
    event_tx: flume::Sender<AppEvent>,
    queue: Arc<Mutex<EventQueue>>,
    closed: Arc<AtomicBool>,
}

impl EventDispatcherTask {
    /// 串行转发队列事件，状态事件依靠异步发送形成背压。
    pub(super) async fn run(self, wake_rx: flume::Receiver<()>) {
        'dispatch: loop {
            match wake_rx.recv_async().await {
                Ok(()) => {}
                Err(_) => break,
            }
            loop {
                let next = { self.queue.lock().pop_front() };
                match next {
                    Some(QueuedTaskEvent::State {
                        event,
                        completion_permit,
                    }) => {
                        if self.event_tx.send_async(*event).await.is_err() {
                            log::warn!("AI 托管任务状态事件通道已关闭，分发器停止");
                            drop(completion_permit);
                            break 'dispatch;
                        }
                        drop(completion_permit);
                    }
                    Some(QueuedTaskEvent::Output { task_id, chunk }) => {
                        let event = AppEvent::Ai(Box::new(AiAppEvent::ManagedTaskOutput {
                            task_id,
                            chunk,
                        }));
                        match self.event_tx.try_send(event) {
                            Ok(()) | Err(flume::TrySendError::Full(_)) => {}
                            Err(flume::TrySendError::Disconnected(_)) => {
                                log::warn!("AI 托管任务输出事件通道已关闭，分发器停止");
                                break 'dispatch;
                            }
                        }
                    }
                    None => break,
                }
            }
            if self.closed.load(Ordering::Acquire) && self.queue.lock().events.is_empty() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{EventEnqueueError, ManagedTaskEventDispatcher};
    use transom_core::{AiAppEvent, AiManagedTaskDto, AiManagedTaskStatus, AppEvent};

    fn started(task_id: &str) -> AppEvent {
        managed_event(task_id, AiManagedTaskStatus::Running)
    }

    fn finished(task_id: &str) -> AppEvent {
        AppEvent::Ai(Box::new(AiAppEvent::ManagedTaskFinished {
            task_id: task_id.to_owned(),
            status: AiManagedTaskStatus::Succeeded,
            exit_code: Some(0),
            summary: "测试完成".to_owned(),
        }))
    }

    fn managed_event(task_id: &str, status: AiManagedTaskStatus) -> AppEvent {
        AppEvent::Ai(Box::new(AiAppEvent::ManagedTaskStarted(AiManagedTaskDto {
            goal_id: None,
            task_id: task_id.to_owned(),
            kind: "test".to_owned(),
            title: "测试任务".to_owned(),
            target_label: "本机".to_owned(),
            status,
            started_at_ms: 0,
            finished_at_ms: None,
            exit_code: None,
            source_call_id: None,
        })))
    }

    fn task_id(event: &AppEvent) -> Option<&str> {
        match event {
            AppEvent::Ai(event) => match event.as_ref() {
                AiAppEvent::ManagedTaskStarted(dto) => Some(&dto.task_id),
                AiAppEvent::ManagedTaskFinished { task_id, .. } => Some(task_id),
                _ => None,
            },
            _ => None,
        }
    }

    #[tokio::test]
    async fn state_events_stay_ordered_while_output_is_bounded() {
        let (event_tx, event_rx) = flume::bounded(1);
        let (dispatcher, wake_rx, task) = ManagedTaskEventDispatcher::new(event_tx.clone(), 8, 8);
        let join = tokio::spawn(task.run(wake_rx));

        event_tx
            .try_send(started("blocker"))
            .expect("测试事件通道应能写入占位事件");
        dispatcher
            .enqueue_state(started("ordered"), None)
            .expect("开始事件应写入队列");
        for index in 0..64 {
            dispatcher.enqueue_output("ordered", format!("chunk-{index}"));
        }
        dispatcher
            .enqueue_state(finished("ordered"), None)
            .expect("结束事件应写入队列");
        tokio::task::yield_now().await;
        assert!(dispatcher.pending_len() <= 16);

        let blocker = tokio::time::timeout(Duration::from_secs(1), event_rx.recv_async())
            .await
            .expect("应收到占位事件")
            .expect("事件通道应保持打开");
        assert_eq!(task_id(&blocker), Some("blocker"));

        let mut ordered = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(1), event_rx.recv_async())
                .await
                .expect("应收到托管任务事件")
                .expect("事件通道应保持打开");
            if let Some(id) = task_id(&event) {
                ordered.push(id.to_owned());
                if id == "ordered" && ordered.len() >= 2 {
                    break;
                }
            }
        }
        assert_eq!(ordered, ["ordered", "ordered"]);

        dispatcher.close();
        join.await.expect("分发器任务不应 panic");
    }

    #[test]
    fn lifecycle_queue_rejects_state_overflow_without_dropping_existing_state() {
        let (event_tx, _event_rx) = flume::bounded(1);
        let (dispatcher, _wake_rx, _task) = ManagedTaskEventDispatcher::new(event_tx, 1, 8);
        dispatcher
            .enqueue_state(started("first"), None)
            .expect("首个状态事件应写入队列");
        assert_eq!(
            dispatcher.enqueue_state(finished("second"), None),
            Err(EventEnqueueError::CapacityExhausted)
        );
    }
}
