use super::parser::*;
use std::time::{Duration, Instant};

#[test]
fn test_cpu_jiffies_and_percent() {
    let sample1 = "cpu  1000 200 300 8000 100 50 20 0\ncpu0 500 100 150 4000 50 25 10 0\n";
    let (idle1, total1) = parse_cpu_jiffies(sample1).expect("Failed to parse cpu1");
    assert_eq!(idle1, 8100);
    assert_eq!(total1, 9670);

    let sample2 = "cpu  1500 200 400 8500 100 50 20 0\n";
    let (idle2, total2) = parse_cpu_jiffies(sample2).expect("Failed to parse cpu2");
    assert_eq!(idle2, 8600);
    assert_eq!(total2, 10770);

    let percent = calculate_cpu_percent((idle1, total1), (idle2, total2));
    assert!(percent > 54.0 && percent < 55.0);
}

#[test]
fn test_meminfo_and_uptime() {
    let mem =
        "MemTotal:       16384000 kB\nMemFree:         2000000 kB\nMemAvailable:   12000000 kB\n";
    let (used, total) = parse_meminfo(mem);
    assert_eq!(total, 16384000 * 1024);
    assert_eq!(used, 4384000 * 1024);

    let uptime = "123456.78 987654.32\n";
    assert_eq!(parse_uptime(uptime), 123456);

    let os = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nVERSION_ID=\"24.04\"\n";
    assert_eq!(parse_os_name(os), "Ubuntu 24.04.1 LTS");
}

#[test]
fn test_parse_uptime_in_combined_output() {
    let combined = "cpu  1000 200 300 8000 100 50 20 0\nMemTotal: 1000 kB\n185200.50 9999.00\nPRETTY_NAME=\"Debian\"\n";
    assert_eq!(parse_uptime(combined), 185200);

    let with_marker = "cpu  1000 200 300 8000 100 50 20 0\n__UPTIME__\n3600.25 1200.00\n__DF__\n";
    assert_eq!(parse_uptime(with_marker), 3600);
}

/// 多挂载点：只保留以 `/` 开头的真实挂载点，重复挂载点去重。
#[test]
fn parse_filesystems_keeps_real_mounts_only() {
    let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
/dev/sda1 1000 400 600 40% /\n\
tmpfs 200 10 190 5% /run\n\
/dev/sdb1 2000 500 1500 25% /data\n\
proc 0 0 0 - /proc\n\
/dev/sda1 1000 400 600 40% /";
    let filesystems = parse_filesystems(df);
    assert_eq!(filesystems.len(), 3);
    assert_eq!(filesystems[0].mount, "/");
    assert_eq!(filesystems[0].used_bytes, 400 * 1024);
    assert_eq!(filesystems[1].mount, "/run");
    assert_eq!(filesystems[2].mount, "/data");
}

/// 每网卡速率按两次累计快照与间隔计算；新网卡首轮速率为零。
#[test]
fn interface_rates_use_previous_snapshot() {
    let previous = vec![("eth0".to_string(), 1_000, 500)];
    let current = vec![
        ("eth0".to_string(), 3_000, 1_500),
        ("wlan0".to_string(), 800, 200),
    ];
    let rates = calculate_interface_rates(&previous, &current, Duration::from_secs(2));
    assert_eq!(rates.len(), 2);
    assert_eq!(rates[0].name, "eth0");
    assert_eq!(rates[0].rx_bytes_per_sec, 1_000);
    assert_eq!(rates[0].tx_bytes_per_sec, 500);
    assert_eq!(rates[1].rx_bytes_per_sec, 0, "首轮无前值应为 0");
}

/// 旧版进程采样行按 `ps -eo pid,ppid,user,%cpu,%mem,rss,comm` 解析。
#[test]
fn parse_processes_reads_ps_columns() {
    let output = "  PID  PPID USER     %CPU %MEM   RSS COMMAND\n\
  1     0 root      0.0  0.1  1024 systemd\n\
4321  4000 deploy   42.5  3.2 65536 cargo build --release\n\
bad line\n";
    let processes = parse_processes(output);
    assert_eq!(processes.len(), 2);
    assert_eq!(processes[1].pid, 4321);
    assert_eq!(processes[1].ppid, 4000);
    assert_eq!(processes[1].user, "deploy");
    assert!((processes[1].cpu_percent - 42.5).abs() < f32::EPSILON);
    assert_eq!(processes[1].rss_bytes, 65536 * 1024);
    assert_eq!(processes[1].cmdline, "cargo build --release");
}

/// 同一 TGID 的线程只保留主线程行，进程级 CPU 和 RSS 不重复聚合。
#[test]
fn parse_processes_groups_threads_by_tgid() {
    let output = "  PID  TGID  PPID USER     %CPU %MEM   RSS COMMAND         COMMAND\n\
 101   100     1 deploy    2.5  1.0  4096 tokio-rt-worker tokio-rt-worker\n\
 100   100     1 deploy   12.5  1.0  4096 transom         /usr/bin/transom\n\
 102   100     1 deploy    1.0  1.0  4096 tokio-rt-worker tokio-rt-worker\n\
 200   200     1 root      3.0  0.2  2048 nginx           nginx: worker\n";
    let processes = parse_processes(output);
    assert_eq!(processes.len(), 2);
    assert_eq!(processes[0].pid, 100);
    assert_eq!(processes[0].ppid, 1);
    assert!((processes[0].cpu_percent - 12.5).abs() < f32::EPSILON);
    assert_eq!(processes[0].rss_bytes, 4096 * 1024);
    assert_eq!(processes[0].cmdline, "transom");
    assert_eq!(processes[0].args.as_deref(), Some("/usr/bin/transom"));
    assert_eq!(processes[1].pid, 200);
}

/// 折叠态按唯一 TGID 计数，同一进程的多个线程不会重复计入。
#[test]
fn parse_process_count_counts_unique_ids() {
    assert_eq!(parse_process_count("1\n2\n3\n"), 3);
    assert_eq!(parse_process_count("  12 \n  34 \n"), 2);
    assert_eq!(parse_process_count("\n\n  56  \n\n"), 1);
    assert_eq!(parse_process_count("100\n100\n100\n200\n"), 2);
    assert_eq!(parse_process_count(""), 0);
}

/// 每核使用率来自独立 jiffies 差；首轮没有前值时不输出伪造数据。
#[test]
fn parse_cpu_cores_and_rates() {
    let sample =
        "cpu  1000 0 500 8000 0 0 0 0\ncpu0 500 0 250 4000 0 0 0 0\ncpu1 500 0 250 4000 0 0 0 0\n";
    let cores = parse_cpu_cores(sample);
    assert_eq!(cores.len(), 2);

    let mut state = StatsSamplerState::default();
    let first = state.ingest(sample, Instant::now());
    assert!(first.cpu_cores.is_empty(), "首轮没有前值");

    let later = "cpu  2000 0 1000 16000 0 0 0 0\ncpu0 1000 0 500 8000 0 0 0 0\ncpu1 1000 0 500 8000 0 0 0 0\n";
    let second = state.ingest(later, Instant::now() + Duration::from_secs(2));
    assert_eq!(second.cpu_cores.len(), 2);
    assert!(second.cpu_cores.iter().all(|core| core.percent > 0.0));
}

#[test]
fn test_parse_disk() {
    let df_output = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n/dev/sda1        104857600  45000000  59857600      43% /\n";
    let (used, total) = parse_disk(df_output);
    assert_eq!(total, 104857600 * 1024);
    assert_eq!(used, 45000000 * 1024);

    let combined = "MemTotal: 100 kB\n__DF__\n文件系统 1024的块 已用 可用 容量 挂载点\n/dev/nvme0n1p6 200000000 150000000 50000000 75% /\n__OS__\n";
    let (used2, total2) = parse_disk(combined);
    assert_eq!(total2, 200000000 * 1024);
    assert_eq!(used2, 150000000 * 1024);
}

#[test]
fn test_parse_swap_and_loadavg() {
    let mem = "MemTotal: 16000000 kB\nMemAvailable: 8000000 kB\nSwapTotal: 4000000 kB\nSwapFree: 1000000 kB\n";
    let (used, total, swap_used, swap_total) = parse_meminfo_full(mem);
    assert_eq!(total, 16000000 * 1024);
    assert_eq!(used, 8000000 * 1024);
    assert_eq!(swap_total, 4000000 * 1024);
    assert_eq!(swap_used, 3000000 * 1024);

    let load_str = "0.45 0.55 0.65 2/300 9999\n";
    let (l1, l2, l3) = parse_loadavg(load_str).expect("内核 loadavg 格式应可解析");
    assert!((l1 - 0.45).abs() < 0.001);
    assert!((l2 - 0.55).abs() < 0.001);
    assert!((l3 - 0.65).abs() < 0.001);

    // uptime 的 `load average:` 段同样可用。
    let uptime = " 10:00:00 up 3 days,  2:03,  1 user,  load average: 1.25, 0.80, 0.42\n";
    let (l1, l2, l3) = parse_loadavg(uptime).expect("uptime 的负载段应可解析");
    assert!((l1 - 1.25).abs() < 0.001);
    assert!((l2 - 0.80).abs() < 0.001);
    assert!((l3 - 0.42).abs() < 0.001);
}

/// 负载必须“解析到才承认”：远程 Windows 主机既没有 /proc/loadavg 也没有
/// uptime 的 load average 段，解析应返回 None，能力位随之为 false。
#[test]
fn parse_loadavg_reports_absence_instead_of_zero() {
    // 典型 Windows 侧输出：只有盘符、服务列表这类带冒号/不含内核负载格式的行。
    let windows = "Volume C: 120 GB\nStatus: Running\n0.00 0.00 0.00\n";
    assert!(
        parse_loadavg(windows).is_none(),
        "Windows 输出不得解析出负载"
    );
    assert!(parse_loadavg("").is_none());

    // 三段数字但没有 `running/total` 段，不是内核 loadavg 格式，不能当真。
    assert!(parse_loadavg("0.10 0.20 0.30\n").is_none());

    // 整段采样输出里缺 __UPTIME__ 之后的负载行时，能力位应为 false。
    let without_load = "cpu  1000 200 300 8000 100 50 20 0\nMemTotal: 1000 kB\n__UPTIME__\n3600.25 1200.00\n__DF__\n";
    let mut state = StatsSamplerState::default();
    let stats = state.ingest(without_load, Instant::now());
    assert!(
        !stats.capabilities.load_average,
        "无负载行时不得声称支持负载"
    );
    assert_eq!(stats.load_avg, (0.0, 0.0, 0.0));

    // 有负载行时能力位为 true，数值照常带出。
    let with_load = "cpu  1000 200 300 8000 100 50 20 0\nMemTotal: 1000 kB\n__UPTIME__\n3600.25 1200.00\n0.45 0.55 0.65 2/300 9999\n__DF__\n";
    let stats = state.ingest(with_load, Instant::now());
    assert!(stats.capabilities.load_average);
    assert!((stats.load_avg.0 - 0.45).abs() < 0.001);

    // 组合解析入口遵循同一规则。
    let (stats, _) = parse_combined_stats(with_load, None);
    assert!(stats.capabilities.load_average);
    let (stats, _) = parse_combined_stats(without_load, None);
    assert!(!stats.capabilities.load_average);
}

#[test]
fn test_parse_ports_and_diagnostics() {
    let ss_out = "__PORTS__\nNetid State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
tcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=1234,fd=3))\n\
tcp LISTEN 0 511 127.0.0.1:6379 0.0.0.0:* users:((\"redis-server\",pid=5678,fd=5))\n\
__SERVICES__\n\
nginx.service loaded failed failed A high performance web server\n\
__OOM__\n\
[12345.67] Out of memory: Killed process 8888 (python3) total-vm:1234kB\n";

    let ports = parse_ports(ss_out);
    assert_eq!(ports.len(), 2);
    assert_eq!(ports[0].port, 22);
    assert_eq!(ports[0].process_name.as_deref(), Some("sshd"));
    assert_eq!(ports[0].pid, Some(1234));
    assert_eq!(ports[1].port, 6379);

    let services = parse_failed_services(ss_out);
    assert_eq!(services.len(), 1);
    assert_eq!(services[0].unit, "nginx.service");
    assert_eq!(services[0].active, "failed");

    let oom = parse_oom_alert(ss_out).expect("应解析出 OOM 事件");
    assert_eq!(oom.pid, 8888);
    assert_eq!(oom.process_name, "python3");
}

/// 能力位必须随数据可得性置位，而不是写死。
///
/// 远端 macOS / Windows 上那套 `/proc` 命令全部失败，`2>/dev/null` 吞掉报错，
/// 只剩 `echo` 出来的分段标记；此时若仍声称有指标，界面会把全 0 画成"空闲"。
#[test]
fn capabilities_follow_data_availability() {
    let linux = "cpu  1000 200 300 8000 100 50 20 0\n\
cpu0 1000 200 300 8000 100 50 20 0\n\
MemTotal: 1000 kB\nMemFree: 400 kB\n\
__UPTIME__\n3600.25 1200.00\n0.45 0.55 0.65 2/300 9999\n\
__DF__\n__NET__\n__OS__\nPRETTY_NAME=\"Debian GNU/Linux 12\"\n\
__PORTS__\ntcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n__SERVICES__\n__OOM__\n";
    let mut state = StatsSamplerState::default();
    let stats = state.ingest(linux, Instant::now());
    assert!(
        stats.capabilities.resource_metrics,
        "有 /proc/stat 就该有整机指标"
    );
    assert!(stats.capabilities.cpu_breakdown);
    assert!(stats.capabilities.load_average);
    assert!(stats.capabilities.linux_diagnostics);

    // 只有分段标记：等价于非 Linux 主机的采样输出。
    let markers_only = "__UPTIME__\n__DF__\n__NET__\n__OS__\n";
    let mut state = StatsSamplerState::default();
    let stats = state.ingest(markers_only, Instant::now());
    assert!(
        !stats.capabilities.resource_metrics,
        "没有 /proc/stat 就不得声称有整机指标"
    );
    assert!(!stats.capabilities.cpu_breakdown);
    assert!(
        !stats.capabilities.linux_diagnostics,
        "没有诊断段就不得渲染空的端口/服务列表"
    );
    assert!(!stats.capabilities.load_average);
    assert_eq!(stats.cpu_percent, 0.0);

    // 诊断段存在但内容为空：命令确实跑过，结果就是"零个失败服务"，
    // 这时必须仍算可得，否则用户会把"真的没有失败服务"误读成"采集不到"。
    let empty_diag = "cpu  1 2 3 4 5 6 7 8\n__PORTS__\n__SERVICES__\n";
    let mut state = StatsSamplerState::default();
    let stats = state.ingest(empty_diag, Instant::now());
    assert!(stats.capabilities.resource_metrics);
    assert!(stats.capabilities.linux_diagnostics);
    assert!(stats.ports.is_empty());

    // 组合解析入口遵循同一规则。
    let (stats, _) = parse_combined_stats(markers_only, None);
    assert!(!stats.capabilities.resource_metrics);
    let (stats, _) = parse_combined_stats(linux, None);
    assert!(stats.capabilities.resource_metrics);
    assert!(stats.capabilities.linux_diagnostics);
}
