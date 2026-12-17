//! AI 托管任务中心（Managed Task Runner）。
//!
//! 设计原理（Why）：
//! - 将耗时命令（本机/远端 Shell、大目录上传、容器/Compose 部署）与子 Agent 统一纳入后台任务表；
//! - 每个任务拥有独立 `task_id`、独立 `CancellationToken`、实时流式日志通道以及可选的远端进程组 PID；
//! - 用户在 UI 上点击单个任务的“停止”按钮时，可精确中止该任务而不打断整轮主对话，并对远端进程组发信号清理。

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt as _;
use parking_lot::Mutex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use transom_ai::ToolError;
use transom_core::{AiAppEvent, AiManagedTaskDto, AiManagedTaskStatus, AppEvent};
use transom_net::SshRemote;
use uuid::Uuid;

use super::panic_payload;
use super::task_events::{EventEnqueueError, ManagedTaskEventDispatcher};

/// 同时运行的托管任务上限。
///
/// 每个任务会预留“开始 + 结束”两个状态事件槽位；限制活动任务数后，
/// 即使 UI 长时间不消费事件，生命周期事件队列也不会越过固定容量。
pub(in crate::controller) const MAX_ACTIVE_MANAGED_TASKS: usize = 64;
const MAX_PENDING_STATE_EVENTS: usize = MAX_ACTIVE_MANAGED_TASKS * 2;
const MAX_PENDING_OUTPUT_EVENTS: usize = MAX_ACTIVE_MANAGED_TASKS * 4;

/// 托管任务无法启动的强类型原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::controller) enum ManagedTaskStartError {
    /// 在途任务已达到并发上限，必须等待已有任务结束。
    CapacityExceeded { limit: usize },
    /// 事件分发器已经关闭，无法可靠通知 UI。
    EventDispatcherClosed,
    /// 生命周期事件队列异常耗尽，无法保证开始与结束事件有序送达。
    EventQueueCapacityExhausted,
}

impl fmt::Display for ManagedTaskStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityExceeded { limit } => {
                write!(
                    formatter,
                    "托管任务并发数已达到上限 {limit}，请等待已有任务结束"
                )
            }
            Self::EventDispatcherClosed => write!(formatter, "托管任务事件分发器已关闭"),
            Self::EventQueueCapacityExhausted => {
                write!(formatter, "托管任务生命周期事件队列容量已耗尽")
            }
        }
    }
}

impl std::error::Error for ManagedTaskStartError {}

/// 将任务启动失败转换为工具执行失败，保留并发上限等可诊断原因。
pub(in crate::controller) fn task_start_error(
    tool: &'static str,
    error: ManagedTaskStartError,
) -> ToolError {
    ToolError::ExecutionFailed {
        tool,
        reason: error.to_string(),
    }
}

struct ActiveTaskEntry {
    cancel: CancellationToken,
    detach: CancellationToken,
    remote: Option<SshRemote>,
    remote_pid: Arc<AtomicU32>,
    steer_queue: Option<Arc<Mutex<VecDeque<String>>>>,
}

/// 启动托管任务的完整参数对象。
pub(in crate::controller) struct ManagedTaskStartSpec<'a> {
    pub(in crate::controller) kind: &'a str,
    pub(in crate::controller) title: &'a str,
    pub(in crate::controller) target_label: &'a str,
    pub(in crate::controller) parent_cancel: &'a CancellationToken,
    pub(in crate::controller) remote: Option<SshRemote>,
    pub(in crate::controller) source_call_id: Option<String>,
    pub(in crate::controller) goal_id: Option<String>,
}

/// 控制平面托管任务注册表。
pub(in crate::controller) struct ManagedTaskRegistry {
    event_dispatcher: ManagedTaskEventDispatcher,
    event_dispatcher_task: Mutex<Option<JoinHandle<()>>>,
    task_slots: Arc<Semaphore>,
    tasks: Mutex<HashMap<String, ActiveTaskEntry>>,
    background: TaskTracker,
}

impl ManagedTaskRegistry {
    /// 创建任务注册表及其唯一事件分发器。
    ///
    /// 分发器 JoinHandle 由注册表持有并在停机时等待，不形成脱管后台任务。
    pub(in crate::controller) fn new(event_tx: flume::Sender<AppEvent>) -> Self {
        let (event_dispatcher, wake_rx, dispatcher_task) = ManagedTaskEventDispatcher::new(
            event_tx,
            MAX_PENDING_STATE_EVENTS,
            MAX_PENDING_OUTPUT_EVENTS,
        );
        let event_dispatcher_task = tokio::spawn(dispatcher_task.run(wake_rx));
        Self {
            event_dispatcher,
            event_dispatcher_task: Mutex::new(Some(event_dispatcher_task)),
            task_slots: Arc::new(Semaphore::new(MAX_ACTIVE_MANAGED_TASKS)),
            tasks: Mutex::new(HashMap::with_capacity(MAX_ACTIVE_MANAGED_TASKS)),
            background: TaskTracker::new(),
        }
    }

    /// 将后台 Future 纳入统一生命周期跟踪，并记录 panic。
    pub(in crate::controller) fn spawn_background<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let handle = self.background.spawn(async move {
            if let Err(payload) = AssertUnwindSafe(future).catch_unwind().await {
                log::error!("AI 后台任务异常崩溃: {}", panic_payload(payload.as_ref()));
            }
        });
        // TaskTracker 已持有任务登记；JoinHandle 本身不需要由调用方保存。
        drop(handle);
    }

    /// 关闭后台任务跟踪，停止接收新的登记。
    pub(in crate::controller) fn close_background(&self) {
        self.background.close();
    }

    /// 等待全部任务与事件分发器退出。
    pub(in crate::controller) async fn wait_background(&self) {
        self.background.wait().await;
        self.event_dispatcher.close();
        let dispatcher_task = self.event_dispatcher_task.lock().take();
        if let Some(task) = dispatcher_task
            && let Err(error) = task.await
        {
            log::warn!("AI 托管任务事件分发器异常退出: {error}");
        }
    }

    fn emit_state(
        &self,
        event: AppEvent,
        completion_permit: Option<OwnedSemaphorePermit>,
    ) -> Result<(), EventEnqueueError> {
        self.event_dispatcher
            .enqueue_state(event, completion_permit)
    }

    /// 注册并启动一个新的托管任务，推送 `ManagedTaskStarted` 事件给 UI。
    ///
    /// # Errors
    ///
    /// 在途任务达到并发上限或事件分发器已关闭时返回错误，调用方不得假装任务已启动。
    pub(in crate::controller) fn start_task(
        self: &Arc<Self>,
        kind: &str,
        title: &str,
        target_label: &str,
        parent_cancel: &CancellationToken,
        remote: Option<SshRemote>,
    ) -> Result<ManagedTaskHandle, ManagedTaskStartError> {
        self.start_task_with_spec(ManagedTaskStartSpec {
            kind,
            title,
            target_label,
            parent_cancel,
            remote,
            source_call_id: None,
            goal_id: None,
        })
    }

    /// 使用完整参数对象注册托管任务，支持归属会话长期目标与来源工具调用。
    ///
    /// # Errors
    ///
    /// 在途任务达到并发上限或事件分发器已关闭时返回错误。
    pub(in crate::controller) fn start_task_with_spec(
        self: &Arc<Self>,
        spec: ManagedTaskStartSpec<'_>,
    ) -> Result<ManagedTaskHandle, ManagedTaskStartError> {
        let ManagedTaskStartSpec {
            kind,
            title,
            target_label,
            parent_cancel,
            remote,
            source_call_id,
            goal_id,
        } = spec;
        let slot_permit = self.task_slots.clone().try_acquire_owned().map_err(|_| {
            ManagedTaskStartError::CapacityExceeded {
                limit: MAX_ACTIVE_MANAGED_TASKS,
            }
        })?;
        let task_id = format!("task-{}", Uuid::new_v4().simple());
        let cancel = parent_cancel.child_token();
        let detach = CancellationToken::new();
        let remote_pid = Arc::new(AtomicU32::new(0));
        self.tasks.lock().insert(
            task_id.clone(),
            ActiveTaskEntry {
                cancel: cancel.clone(),
                detach: detach.clone(),
                remote,
                remote_pid: remote_pid.clone(),
                steer_queue: None,
            },
        );
        let dto = AiManagedTaskDto {
            task_id: task_id.clone(),
            goal_id,
            kind: kind.to_owned(),
            title: title.to_owned(),
            target_label: target_label.to_owned(),
            status: AiManagedTaskStatus::Running,
            started_at_ms: now_epoch_ms(),
            finished_at_ms: None,
            exit_code: None,
            source_call_id,
        };
        if let Err(error) = self.emit_state(
            AppEvent::Ai(Box::new(AiAppEvent::ManagedTaskStarted(dto))),
            None,
        ) {
            self.tasks.lock().remove(&task_id);
            return Err(match error {
                EventEnqueueError::Closed => ManagedTaskStartError::EventDispatcherClosed,
                EventEnqueueError::CapacityExhausted => {
                    ManagedTaskStartError::EventQueueCapacityExhausted
                }
            });
        }
        Ok(ManagedTaskHandle {
            task_id,
            cancel,
            detach,
            remote_pid,
            registry: self.clone(),
            slot_permit: Some(slot_permit),
            finished: false,
            line_buf: Mutex::new(String::new()),
            pgid_parsed: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// 为子 Agent 等可交互任务绑定中途引导（Steer）指令队列。
    pub(in crate::controller) fn attach_steer_queue(
        &self,
        task_id: &str,
        queue: Arc<Mutex<VecDeque<String>>>,
    ) {
        if let Some(entry) = self.tasks.lock().get_mut(task_id) {
            entry.steer_queue = Some(queue);
        }
    }

    /// 向正在运行的子 Agent 注入追加指令，并同步推送一条日志标记。
    pub(in crate::controller) fn steer_task(&self, task_id: &str, message: String) -> bool {
        let queue = self
            .tasks
            .lock()
            .get(task_id)
            .and_then(|e| e.steer_queue.clone());
        let Some(queue) = queue else {
            return false;
        };
        let trimmed = message.trim().to_owned();
        if trimmed.is_empty() {
            return false;
        }
        queue.lock().push_back(trimmed.clone());
        self.event_dispatcher
            .enqueue_output(task_id, format!("[追加指令] {trimmed}\n"));
        true
    }

    /// 触发单个任务“转入后台不阻塞主对话”。
    pub(in crate::controller) fn detach_task(&self, task_id: &str) -> bool {
        let guard = self.tasks.lock();
        if let Some(entry) = guard.get(task_id) {
            entry.detach.cancel();
            true
        } else {
            false
        }
    }

    /// 取消单个托管任务；若存在远端进程组 PID，则返回 `(SshRemote, pid)` 供异步清理。
    pub(in crate::controller) fn cancel_task(&self, task_id: &str) -> Option<(SshRemote, u32)> {
        let guard = self.tasks.lock();
        let entry = guard.get(task_id)?;
        entry.cancel.cancel();
        let pid = entry.remote_pid.load(Ordering::Acquire);
        entry
            .remote
            .clone()
            .filter(|_| pid > 0)
            .map(|remote| (remote, pid))
    }

    /// 取消当前全部在途托管任务（控制平面停机时调用）。
    pub(in crate::controller) fn cancel_all(&self) {
        let guard = self.tasks.lock();
        for entry in guard.values() {
            entry.cancel.cancel();
        }
    }
}

/// 单个托管任务的运行期句柄（支持实时流式日志与完成回收）。
pub(in crate::controller) struct ManagedTaskHandle {
    pub(in crate::controller) task_id: String,
    pub(in crate::controller) cancel: CancellationToken,
    pub(in crate::controller) detach: CancellationToken,
    remote_pid: Arc<AtomicU32>,
    registry: Arc<ManagedTaskRegistry>,
    slot_permit: Option<OwnedSemaphorePermit>,
    finished: bool,
    line_buf: Mutex<String>,
    pgid_parsed: std::sync::atomic::AtomicBool,
}

impl ManagedTaskHandle {
    /// 推送一段实时输出（自动剥离内部 `__TRANSOM_PGID__:<pid>` 标记行）。
    pub(in crate::controller) fn emit_chunk(&self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let chunk = if !self.pgid_parsed.load(Ordering::Acquire) {
            let mut buf = self.line_buf.lock();
            buf.push_str(raw);
            if let Some(nl) = buf.find('\n') {
                let first_line = buf[..nl].trim();
                if let Some(pid_str) = first_line.strip_prefix("__TRANSOM_PGID__:") {
                    if let Ok(pid) = pid_str.trim().parse::<u32>() {
                        self.remote_pid.store(pid, Ordering::Release);
                    }
                    self.pgid_parsed.store(true, Ordering::Release);
                    buf[nl + 1..].to_owned()
                } else {
                    self.pgid_parsed.store(true, Ordering::Release);
                    std::mem::take(&mut *buf)
                }
            } else if buf.len() > 64 || !buf.starts_with("__TRANSOM_PGID__:") {
                self.pgid_parsed.store(true, Ordering::Release);
                std::mem::take(&mut *buf)
            } else {
                String::new()
            }
        } else {
            raw.to_owned()
        };

        if !chunk.is_empty() {
            self.registry
                .event_dispatcher
                .enqueue_output(&self.task_id, chunk);
        }
    }

    /// 标记任务结束并发送 `ManagedTaskFinished` 事件。
    pub(in crate::controller) fn finish(
        mut self,
        status: AiManagedTaskStatus,
        exit_code: Option<i32>,
        summary: impl Into<String>,
    ) {
        self.finish_inner(status, exit_code, summary.into());
    }

    fn finish_inner(
        &mut self,
        status: AiManagedTaskStatus,
        exit_code: Option<i32>,
        summary: String,
    ) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.registry.tasks.lock().remove(&self.task_id);
        let event = AppEvent::Ai(Box::new(AiAppEvent::ManagedTaskFinished {
            task_id: self.task_id.clone(),
            status,
            exit_code,
            summary,
        }));
        if let Err(error) = self.registry.emit_state(event, self.slot_permit.take()) {
            log::warn!(
                "发送 AI 托管任务结束事件失败，任务: {}，原因: {error:?}",
                self.task_id
            );
        }
    }
}

impl Drop for ManagedTaskHandle {
    fn drop(&mut self) {
        if !self.finished {
            let status = if self.cancel.is_cancelled() {
                AiManagedTaskStatus::Cancelled
            } else {
                AiManagedTaskStatus::Failed
            };
            self.finish_inner(status, None, "任务已结束".to_owned());
        }
    }
}

/// 为远端命令包裹进程组/子进程 PID 上报头，保持退出码不变。
pub(in crate::controller) fn wrap_remote_command_with_pgid(command: &str) -> String {
    let escaped = command.replace('\'', "'\"'\"'");
    format!("sh -c '{escaped}' & _tp=$!; printf '__TRANSOM_PGID__:%s\\n' \"$_tp\"; wait \"$_tp\"")
}

/// 剥离捕获输出首行可能残留的 `__TRANSOM_PGID__:<pid>` 标记行。
pub(in crate::controller) fn strip_pgid_marker(stdout: &str) -> String {
    if let Some(rest) = stdout.strip_prefix("__TRANSOM_PGID__:")
        && let Some(nl) = rest.find('\n')
    {
        return rest[nl + 1..].to_owned();
    }
    stdout.to_owned()
}

/// 限时向远端进程发送 `TERM` / `KILL` 信号以清理残留进程组。
pub(in crate::controller) async fn kill_remote_pid(remote: SshRemote, pid: u32) {
    let cmd = format!(
        "kill -TERM -{pid} {pid} 2>/dev/null || true; sleep 1; kill -KILL -{pid} {pid} 2>/dev/null || true"
    );
    match tokio::time::timeout(Duration::from_secs(5), remote.exec_command_capture(&cmd)).await {
        Ok(Ok(result)) if result.exit_status == Some(0) => {}
        Ok(Ok(result)) => log::warn!(
            "清理远端托管任务进程组返回异常退出码，PID: {pid}，退出码: {:?}，stderr: {}",
            result.exit_status,
            result.stderr
        ),
        Ok(Err(err)) => log::warn!("清理远端托管任务进程组失败，PID: {pid}，原因: {err}"),
        Err(_) => log::warn!("清理远端托管任务进程组超时（5 秒），PID: {pid}"),
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
