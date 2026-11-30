//! 状态栏数值格式化单元测试。

use super::metrics::{StatusBarMetricsView, StatusMetricsValues};
use super::{format_compact_size, format_rate};

#[test]
fn formats_rates_with_compact_units() {
    assert_eq!(format_rate(0), "0B/s");
    assert_eq!(format_rate(512), "512B/s");
    assert_eq!(format_rate(1536), "1.5K/s");
    assert_eq!(format_rate(1024 * 1024), "1.0M/s");
    assert_eq!(format_rate(3 * 1024 * 1024 * 1024), "3.0G/s");
    assert_eq!(format_rate(1024 * 1024 / 2), "512K/s");
}

#[test]
fn formats_sizes_with_one_decimal_below_hundred() {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    const TIB: u64 = GIB * 1024;
    // 不足 1 KiB 仍是字节，不带小数。
    assert_eq!(format_compact_size(0), "0B");
    assert_eq!(format_compact_size(1023), "1023B");
    // 小于 100 保留一位小数：小内存机器不再被抹成整数。
    assert_eq!(format_compact_size(KIB), "1.0K");
    assert_eq!(format_compact_size(1536 * MIB), "1.5G");
    assert_eq!(format_compact_size(15 * GIB + GIB / 2), "15.5G");
    // 大于等于 100 取整，避免 `999.9G` 这类长串挤掉百分比。
    assert_eq!(format_compact_size(512 * GIB), "512G");
    assert_eq!(format_compact_size(1023 * GIB), "1023G");
    // TB 级磁盘自动进位，不会显示成 `1863G`。
    assert_eq!(format_compact_size(1536 * GIB), "1.5T");
    assert_eq!(format_compact_size(TIB), "1.0T");
}

/// 空快照与空状态一致；状态文案或 SSH 标记变化时立即判定为不一致。
#[test]
fn metrics_snapshot_matches_status_and_mode() {
    let view = StatusBarMetricsView::new();
    assert!(view.matches(None, None, false, None));
    assert!(!view.matches(None, None, false, Some("正在连接")));
    assert!(!view.matches(None, None, true, None));
}

/// 轻量快照只复制状态栏真正消费的字段，数值与系统名必须原样保留。
#[test]
fn metrics_values_keep_consumed_fields() {
    let stats = transom_core::SystemStats {
        cpu_percent: 42.5,
        mem_used_bytes: 7,
        mem_total_bytes: 9,
        disk_used_bytes: 3,
        disk_total_bytes: 5,
        os_name: "Transom Linux".to_string(),
        uptime_secs: 11,
        capabilities: transom_core::SystemStatsCapabilities {
            resource_metrics: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let values = StatusMetricsValues::from(&stats);
    assert!((values.cpu_percent - 42.5).abs() < f32::EPSILON);
    assert_eq!(values.mem_used_bytes, 7);
    assert_eq!(values.mem_total_bytes, 9);
    assert_eq!(values.disk_used_bytes, 3);
    assert_eq!(values.disk_total_bytes, 5);
    assert_eq!(values.os_name, "Transom Linux");
    assert_eq!(values.uptime_secs, 11);
    // CPU 徽标的可见性依赖这个位：远端 macOS/Windows 上必须原样带过来为 false。
    assert!(values.resource_metrics);
}
