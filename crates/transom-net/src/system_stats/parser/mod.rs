//! 系统指标输出解析：CPU、内存、磁盘、网卡、进程与合并采样。

use std::time::{Duration, Instant};
use transom_core::{CoreUsage, SystemStats};

mod cpu;
mod disk;
mod memory;
mod network;
mod processes;
mod system;

pub use self::cpu::*;
pub use self::disk::*;
pub use self::memory::*;
pub use self::network::*;
pub use self::processes::*;
pub use self::system::*;

/// 跨采样轮次的累计状态：CPU 总量、每个核心与网卡累计字节。
#[derive(Debug, Default)]
pub struct StatsSamplerState {
    previous_cpu_times: Option<CpuTimesSnapshot>,
    previous_cores: Vec<(u64, u64)>,
    previous_net: Vec<(String, u64, u64)>,
    previous_at: Option<Instant>,
}

impl StatsSamplerState {
    /// 解析一轮组合输出并推进内部状态。
    pub fn ingest(&mut self, output: &str, now: Instant) -> SystemStats {
        let curr_cpu_times = parse_cpu_times(output);
        // `/proc/stat` 的首行 `cpu ...` 是 Linux 独有特征：远端 macOS / Windows
        // 的输出里只剩下 `echo` 出来的分段标记，据此判定整机指标是否真实可得。
        let has_resource_metrics = curr_cpu_times.is_some();
        let (cpu_percent, cpu_iowait_percent, cpu_system_percent, cpu_user_percent) =
            match (self.previous_cpu_times, curr_cpu_times) {
                (Some(previous), Some(current)) => calculate_cpu_breakdown(previous, current),
                _ => (0.0, 0.0, 0.0, 0.0),
            };
        self.previous_cpu_times = curr_cpu_times;

        let cores = parse_cpu_cores(output);
        let cpu_cores = if self.previous_cores.len() == cores.len() {
            self.previous_cores
                .iter()
                .zip(&cores)
                .enumerate()
                .map(|(index, (previous, current))| CoreUsage {
                    index,
                    percent: calculate_cpu_percent(*previous, *current),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.previous_cores = cores;

        let interfaces_snapshot = parse_net_dev_interfaces(output);
        let elapsed = self.previous_at.map_or(Duration::ZERO, |previous| {
            now.saturating_duration_since(previous)
        });
        let interfaces =
            calculate_interface_rates(&self.previous_net, &interfaces_snapshot, elapsed);
        if !interfaces_snapshot.is_empty() {
            self.previous_net = interfaces_snapshot;
        }
        self.previous_at = Some(now);

        let (mem_used_bytes, mem_total_bytes, swap_used_bytes, swap_total_bytes) =
            parse_meminfo_full(output);
        let (disk_used_bytes, disk_total_bytes) = parse_disk(output);
        let filesystems = parse_filesystems(output);
        let load_avg = parse_loadavg(output);
        // 解析成功才承认支持负载：远程 Windows 主机没有 /proc/loadavg，
        // 能力位随之为 false，界面隐藏负载行而不是显示 0.00。
        let has_load_average = load_avg.is_some();
        let ports = parse_ports(output);
        let failed_services = parse_failed_services(output);
        let recent_oom = parse_oom_alert(output);
        // 诊断段只在调度层请求诊断的那一轮出现；没请求的轮次这里为 false，
        // 由远端采样器用上一份缓存的能力位补齐，避免卡片随降频节奏闪烁。
        let has_linux_diagnostics = output.contains("__PORTS__") || output.contains("__SERVICES__");

        SystemStats {
            cpu_percent,
            mem_used_bytes,
            mem_total_bytes,
            disk_used_bytes,
            disk_total_bytes,
            uptime_secs: parse_uptime(output),
            os_name: parse_os_name(output),
            load_avg: load_avg.unwrap_or_default(),
            cpu_iowait_percent,
            cpu_system_percent,
            cpu_user_percent,
            swap_used_bytes,
            swap_total_bytes,
            cpu_cores,
            filesystems,
            interfaces,
            ports,
            failed_services,
            recent_oom,
            capabilities: transom_core::SystemStatsCapabilities {
                resource_metrics: has_resource_metrics,
                cpu_breakdown: has_resource_metrics,
                load_average: has_load_average,
                linux_diagnostics: has_linux_diagnostics,
            },
        }
    }
}
