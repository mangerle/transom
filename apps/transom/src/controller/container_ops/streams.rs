//! 日志、统计、进程与 exec 长任务。

use super::*;

/// 日志事件批量上限：避免每 8KB 日志块都走一次事件总线与整窗重绘。
const LOG_BATCH_BYTES: usize = 64 * 1024;
/// 日志批量时间窗口；低吞吐时最多延迟这么久。
const LOG_BATCH_INTERVAL: Duration = Duration::from_millis(100);

/// 把连续日志块合并成较少的事件；窗口满或超时立即投递。
struct LogBatcher<'a> {
    event_tx: &'a flume::Sender<transom_core::AppEvent>,
    request_id: ContainerRequestId,
    pending: Vec<u8>,
    last_flush: tokio::time::Instant,
}

impl<'a> LogBatcher<'a> {
    fn new(
        event_tx: &'a flume::Sender<transom_core::AppEvent>,
        request_id: ContainerRequestId,
    ) -> Self {
        Self {
            event_tx,
            request_id,
            pending: Vec::with_capacity(LOG_BATCH_BYTES),
            last_flush: tokio::time::Instant::now(),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        if self.pending.len() >= LOG_BATCH_BYTES || self.last_flush.elapsed() >= LOG_BATCH_INTERVAL
        {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.pending);
        if self
            .event_tx
            .try_send(
                ContainerAppEvent::LogsChunk {
                    request_id: self.request_id,
                    bytes,
                }
                .into(),
            )
            .is_err()
        {
            log::debug!(
                "容器日志事件队列已满，丢弃一批日志，请求: {}",
                self.request_id
            );
        }
        self.last_flush = tokio::time::Instant::now();
    }
}

pub(super) fn handle(state: &mut ControllerState, ctx: &ControllerCtx, command: ContainerCommand) {
    match command {
        ContainerCommand::Cancel { tab_id, request_id } => {
            cancel_task(state, ctx, tab_id, request_id)
        }
        ContainerCommand::ExecTerminal {
            tab_id,
            request_id,
            options,
            size,
        } => spawn_exec_terminal(state, ctx, tab_id, request_id, options, size),
        ContainerCommand::Logs {
            tab_id,
            request_id,
            container,
            tail,
            follow,
            timestamps,
        } => spawn_log_stream(
            state,
            ctx,
            LogStreamParams {
                tab_id,
                request_id,
                target: LogStreamTarget::Container(container),
                tail,
                follow,
                timestamps,
            },
        ),
        ContainerCommand::ProjectLogs {
            tab_id,
            request_id,
            project: _,
            containers,
            tail,
            follow,
            timestamps,
        } => spawn_log_stream(
            state,
            ctx,
            LogStreamParams {
                tab_id,
                request_id,
                target: LogStreamTarget::Project(containers),
                tail,
                follow,
                timestamps,
            },
        ),
        ContainerCommand::Stats {
            tab_id,
            request_id,
            container,
            enabled,
            interval_ms: _,
        } => spawn_stats_stream(state, ctx, tab_id, request_id, container, enabled),
        ContainerCommand::ListProcesses {
            tab_id,
            request_id,
            container,
        } => one_shot(
            state,
            ctx,
            tab_id,
            request_id,
            move |engine| async move { engine.list_processes(&container).await },
            |request_id, processes| ContainerAppEvent::ProcessesListed {
                request_id,
                processes,
            },
        ),
        _ => {}
    }
}

fn spawn_exec_terminal(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    tab_id: TabId,
    request_id: ContainerRequestId,
    options: transom_core::ContainerConnection,
    size: transom_core::TerminalSize,
) {
    let Some((engine, cancel)) = register_long_task(state, ctx, tab_id, request_id) else {
        return;
    };
    let event_tx = ctx.event_tx.clone();
    spawn_long(state, ctx, tab_id, request_id, cancel, async move {
        match transom_container::open_exec(&engine, &options, size).await {
            Ok((io, exit)) => {
                send_event(
                    &event_tx,
                    ContainerAppEvent::ExecReady {
                        tab_id,
                        request_id,
                        io: Box::new(io),
                        exit,
                    },
                )
                .await;
            }
            Err(error) => send_failed(&event_tx, request_id, error).await,
        }
    });
}

enum LogStreamTarget {
    Container(String),
    Project(Vec<String>),
}

struct LogStreamParams {
    tab_id: TabId,
    request_id: ContainerRequestId,
    target: LogStreamTarget,
    tail: usize,
    follow: bool,
    timestamps: bool,
}

fn spawn_log_stream(state: &mut ControllerState, ctx: &ControllerCtx, params: LogStreamParams) {
    let LogStreamParams {
        tab_id,
        request_id,
        target,
        tail,
        follow,
        timestamps,
    } = params;
    let Some((engine, cancel)) = register_long_task(state, ctx, tab_id, request_id) else {
        return;
    };
    let event_tx = ctx.event_tx.clone();
    spawn_long(
        state,
        ctx,
        tab_id,
        request_id,
        Arc::clone(&cancel),
        async move {
            let mut batcher = LogBatcher::new(&event_tx, request_id);
            let mut sink = |bytes: Vec<u8>| batcher.push(&bytes);
            let options = transom_container::LogStreamOptions {
                tail,
                follow,
                timestamps,
                cancel: &cancel,
            };
            let result = match target {
                LogStreamTarget::Container(container) => {
                    transom_container::stream_logs(&engine, &container, options, &mut sink).await
                }
                LogStreamTarget::Project(containers) => {
                    transom_container::stream_project_logs(&engine, containers, options, &mut sink)
                        .await
                }
            };
            drop(sink);
            batcher.flush();
            match result {
                Ok(()) | Err(transom_container::ContainerError::Cancelled) => {}
                Err(error) => send_failed(&event_tx, request_id, error).await,
            }
            send_event(&event_tx, ContainerAppEvent::LogsClosed { request_id }).await;
        },
    );
}

fn spawn_stats_stream(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    tab_id: TabId,
    request_id: ContainerRequestId,
    container: String,
    enabled: bool,
) {
    if !enabled {
        cancel_task(state, ctx, tab_id, request_id);
        return;
    }
    let Some((engine, cancel)) = register_long_task(state, ctx, tab_id, request_id) else {
        log::warn!("容器统计未能启动，容器: {container}，标签: {tab_id}");
        return;
    };
    log::info!("容器统计流已启动，容器: {container}");
    let event_tx = ctx.event_tx.clone();
    spawn_long(
        state,
        ctx,
        tab_id,
        request_id,
        Arc::clone(&cancel),
        async move {
            stream_stats_with_reconnect(engine, container, cancel, event_tx, request_id).await;
        },
    );
}

/// 维护一条统计流：流断开后指数退避重连，短暂失败保留 UI 上一帧。
async fn stream_stats_with_reconnect(
    engine: Engine,
    container: String,
    cancel: Arc<AtomicBool>,
    event_tx: flume::Sender<transom_core::AppEvent>,
    request_id: ContainerRequestId,
) {
    let local_engine = is_local_engine(&engine);
    let mut failures = 0u32;
    let mut samples = 0u64;
    let mut cached_host_load: Option<(f32, f32, f32)> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let (stats_tx, mut stats_rx) = tokio::sync::watch::channel::<Option<ContainerStats>>(None);
        let stream_engine = engine.clone();
        let stream_container = container.clone();
        let stream_cancel = Arc::clone(&cancel);
        let mut stream_task = tokio::spawn(async move {
            let mut sink = |stats: ContainerStats| {
                let _ = stats_tx.send(Some(stats));
            };
            stream_engine
                .stream_container_stats(&stream_container, &stream_cancel, &mut sink)
                .await
        });

        let outcome = loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(250)) => {
                    if cancel.load(Ordering::Relaxed) {
                        stream_task.abort();
                        let _ = stream_task.await;
                        return;
                    }
                }
                changed = stats_rx.changed() => {
                    if changed.is_err() {
                        continue;
                    }
                    let Some(mut stats) = stats_rx.borrow_and_update().clone() else {
                        continue;
                    };
                    failures = 0;
                    samples = samples.saturating_add(1);
                    if (samples == 1 || samples.is_multiple_of(5))
                        && local_engine
                        // Windows 没有 load average，采到的恒为 0，不填就不会渲染该行。
                        && transom_platform::system::supports_load_average()
                        && let Ok(Ok(load)) = tokio::time::timeout(
                            Duration::from_secs(1),
                            tokio::task::spawn_blocking(transom_platform::system::load_average),
                        )
                        .await
                    {
                        cached_host_load = Some(load);
                    }
                    stats.host_load = cached_host_load;
                    let event = ContainerAppEvent::StatsUpdated {
                        request_id,
                        container: container.clone(),
                        stats,
                    };
                    if tokio::time::timeout(
                        Duration::from_secs(1),
                        send_event(&event_tx, event),
                    )
                    .await
                    .is_err()
                    {
                        log::debug!("容器统计事件投递超时，等待下一帧覆盖，请求: {request_id}");
                    }
                }
                result = &mut stream_task => break result,
            }
        };

        if cancel.load(Ordering::Relaxed) {
            return;
        }
        failures = failures.saturating_add(1);
        let message = match outcome {
            Ok(Ok(())) => "统计流已结束".to_string(),
            Ok(Err(error)) => error.to_string(),
            Err(error) if error.is_panic() => "统计流任务异常退出".to_string(),
            Err(_) => "统计流任务被取消".to_string(),
        };
        log::warn!("容器统计流中断，容器: {container}，连续失败: {failures}，原因: {message}");
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            send_event(
                &event_tx,
                ContainerAppEvent::StatsUnavailable {
                    request_id,
                    error: message,
                },
            ),
        )
        .await;
        let backoff = Duration::from_secs(1u64 << failures.min(3));
        let mut remaining = backoff;
        while !remaining.is_zero() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let step = remaining.min(Duration::from_millis(250));
            tokio::time::sleep(step).await;
            remaining = remaining.saturating_sub(step);
        }
    }
}
