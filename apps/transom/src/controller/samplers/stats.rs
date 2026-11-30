//! 系统指标采样器（CPU、内存、磁盘分段执行与降频调度）。

use super::common::send_overwritable;
use transom_core::FilesystemUsage;
use transom_core::{
    AppEvent, ConnectionId, HostAppEvent, SystemStats, SystemStatsCapabilities, TabId,
};
use transom_net::{RemoteOs, SshRemote, StatsSamplerState};

/// 最近一次 df 结果的缓存形态：(已用字节, 总字节, 挂载点明细)。
pub(crate) type CachedDisk = (u64, u64, Vec<FilesystemUsage>);
/// 最近一次诊断结果的缓存形态：(端口, 失败服务, OOM, 该轮诊断是否真实可得)。
///
/// 能力位必须和数据一起缓存：诊断段按 [`DIAG_EVERY_N_ROUNDS`] 降频，未请求
/// 诊断的轮次解析出的 `linux_diagnostics` 是 false，不补回来卡片会随节奏闪烁。
pub(crate) type CachedDiag = (
    Vec<transom_core::PortListeningInfo>,
    Vec<transom_core::FailedServiceInfo>,
    Option<transom_core::OomAlert>,
    bool,
);

/// 远端统计采样的周期。
pub(crate) const STATS_SAMPLE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// 磁盘明细（df）与系统诊断数据在统计采样中的降频比例：每 N 轮携带一次。
pub(crate) const DF_EVERY_N_ROUNDS: u64 = 3;
pub(crate) const DIAG_EVERY_N_ROUNDS: u64 = 3;

/// 单次采样命令与信号操作共用的超时。
pub(crate) const COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 远端平台探测的超时。
///
/// 只跑一条 `uname -s`，正常在几十毫秒内返回；给 5 秒是为了容忍链路抖动，
/// 超时按"无法判断"处理，不把网络问题误判成"平台不支持"。
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 组装一轮统计采样的远端命令；OS 标识、df 与诊断段按需附带。
pub(crate) fn stats_sample_command(
    include_os: bool,
    include_df: bool,
    include_diag: bool,
) -> String {
    let mut cmd = String::from(
        "cat /proc/stat /proc/meminfo /proc/net/dev 2>/dev/null; echo \"__UPTIME__\"; cat /proc/uptime /proc/loadavg 2>/dev/null; echo \"__DF__\"",
    );
    if include_df {
        cmd.push_str("; df -P -k 2>/dev/null");
    }
    cmd.push_str("; echo \"__NET__\"; cat /proc/net/dev 2>/dev/null");
    if include_os {
        cmd.push_str("; echo \"__OS__\"; cat /etc/os-release 2>/dev/null");
    }
    if include_diag {
        cmd.push_str("; echo \"__PORTS__\"; (ss -tulpn 2>/dev/null || netstat -tulpn 2>/dev/null); echo \"__SERVICES__\"; systemctl list-units --type=service --state=failed --no-legend 2>/dev/null; echo \"__OOM__\"; (dmesg -T 2>/dev/null || dmesg 2>/dev/null) | grep -i \"oom-killer\" | tail -n 1");
    }
    cmd
}

/// 探测远端平台；`None` 表示探测本身失败（通道错误或超时），无法判断。
///
/// 设计原理（Why）：只发一条 `uname -s`——任何 POSIX shell 都有它、输出稳定，
/// 且不依赖 `;` 这类分隔符（`cmd.exe` 不认分号，复合命令会在那里静默失败）。
/// Windows 上这条命令不存在，stdout 为空、报错走 stderr，正好是"非 Linux"信号。
async fn probe_remote_os(remote: &SshRemote) -> Option<RemoteOs> {
    let probe = tokio::time::timeout(PROBE_TIMEOUT, remote.exec_command_capture("uname -s")).await;
    match probe {
        Ok(Ok(output)) => Some(RemoteOs::from_uname(&output.stdout)),
        // 通道错误或超时：不把链路问题当成平台问题，沿用原有采样路径。
        _ => None,
    }
}

/// 非 Linux 主机的降级快照：能力位全部关闭，界面显示"指标不可用"。
///
/// 数值字段保持 0，但因为 `resource_metrics` 为 false，界面不会把它们渲染成
/// 真实占用；`os_name` 只在认得出来时填写，认不出就留空让状态栏徽章隐藏。
fn unsupported_remote_stats(os: RemoteOs) -> SystemStats {
    SystemStats {
        os_name: os.display_name().unwrap_or_default().to_string(),
        capabilities: SystemStatsCapabilities::default(),
        ..SystemStats::default()
    }
}

/// 远端系统统计采样：每 [`STATS_SAMPLE_INTERVAL`] exec 一组只读命令。
pub(crate) fn spawn_remote_stats_sampler(
    remote: SshRemote,
    tab_id: TabId,
    connection_id: ConnectionId,
    event_tx: flume::Sender<AppEvent>,
    sampling: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut state = StatsSamplerState::default();
        let mut interval = tokio::time::interval(STATS_SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        // 先确认对方是不是 Linux：`/proc`、`ss`、`systemctl` 只在 Linux 上存在。
        // 非 Linux 主机继续发那套命令只会得到一份全 0 的指标，并把系统名兜底
        // 成 "Linux"；这里发一份诚实的降级快照后结束采样任务。
        if let Some(os) = probe_remote_os(&remote).await
            && !os.supports_proc_metrics()
        {
            let _ = send_overwritable(
                &event_tx,
                HostAppEvent::SystemStatsUpdated {
                    tab_id,
                    connection_id,
                    stats: Box::new(unsupported_remote_stats(os)),
                }
                .into(),
                "系统统计",
            );
            return;
        }

        interval.tick().await;

        let mut cached_os: Option<String> = None;
        let mut cached_disk: Option<CachedDisk> = None;
        let mut cached_diag: Option<CachedDiag> = None;
        let mut timeout_warned = false;
        let mut round: u64 = 0;
        loop {
            if !sampling.load(std::sync::atomic::Ordering::Relaxed) {
                interval.tick().await;
                continue;
            }
            let include_df = round.is_multiple_of(DF_EVERY_N_ROUNDS);
            let include_diag = round.is_multiple_of(DIAG_EVERY_N_ROUNDS);
            round = round.wrapping_add(1);
            let cmd = stats_sample_command(cached_os.is_none(), include_df, include_diag);
            let exec = tokio::time::timeout(COMMAND_TIMEOUT, remote.exec_command(&cmd)).await;
            match exec {
                Ok(Ok(output)) if !output.is_empty() => {
                    let mut stats = state.ingest(&output, std::time::Instant::now());
                    match &cached_os {
                        Some(cached) => stats.os_name = cached.clone(),
                        None => cached_os = Some(stats.os_name.clone()),
                    }
                    if include_df {
                        cached_disk = Some((
                            stats.disk_used_bytes,
                            stats.disk_total_bytes,
                            stats.filesystems.clone(),
                        ));
                    } else if let Some((used, total, filesystems)) = &cached_disk {
                        stats.disk_used_bytes = *used;
                        stats.disk_total_bytes = *total;
                        stats.filesystems.clone_from(filesystems);
                    }
                    if include_diag {
                        cached_diag = Some((
                            stats.ports.clone(),
                            stats.failed_services.clone(),
                            stats.recent_oom.clone(),
                            stats.capabilities.linux_diagnostics,
                        ));
                    } else if let Some((ports, failed_services, recent_oom, available)) =
                        &cached_diag
                    {
                        stats.ports.clone_from(ports);
                        stats.failed_services.clone_from(failed_services);
                        stats.recent_oom.clone_from(recent_oom);
                        // 能力位跟数据一起沿用，否则每个降频轮次都会把它算回 false。
                        stats.capabilities.linux_diagnostics = *available;
                    }
                    if !send_overwritable(
                        &event_tx,
                        HostAppEvent::SystemStatsUpdated {
                            tab_id,
                            connection_id,
                            stats: Box::new(stats),
                        }
                        .into(),
                        "系统统计",
                    ) {
                        break;
                    }
                }
                // 空输出（远端命令整体失败）或通道错误：连接已不可用，停止采样。
                Ok(_) => break,
                // 超时：连接可能仍然健康，只跳过本轮并保留上一份数据；首次按
                // warn 留痕，持续超时降为 debug，避免每轮刷一条告警。
                Err(_) => {
                    if timeout_warned {
                        log::debug!("远端系统统计采样再次超时，已跳过本轮，标签: {tab_id}");
                    } else {
                        timeout_warned = true;
                        log::warn!(
                            "远端系统统计采样超时，已跳过本轮并保留上一份数据，标签: {tab_id}，超时: {} 秒",
                            COMMAND_TIMEOUT.as_secs()
                        );
                    }
                }
            }
            interval.tick().await;
        }
    })
}
