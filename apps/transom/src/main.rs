// Windows 默认给二进制链接控制台子系统：双击启动时会额外弹出一个黑框终端，
// 且该控制台窗口在应用运行期间一直挂着。这里显式声明 GUI 子系统，让入口走
// WinMain 语义；标准句柄仍然可用（`--mcp-stdio` 由调用方以管道重定向注入），
// 因此子命令模式不受影响。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod controller;
mod deep_link;
mod local_pty;
mod logging;
mod mcp_stdio;
mod pty_broker;

use controller::{Controller, ControllerStores};
use std::io::Write as _;
use std::sync::Arc;
use transom_core::{AppEvent, DeepLinkRequest, LogLevel, SerialPortProvider};
use transom_net::SystemSerialPortProvider;

fn main() -> anyhow::Result<()> {
    // 日志必须最先装配：后面的单实例交接、存储建目录与控制器启动都要留痕。
    //
    // 级别取环境变量覆盖，否则退回默认档 `info`；设置页里配的级别由界面读到配置后
    // 立即补上（`transom_ui::run` 里那一次 `log::set_max_level`）。不在这里先读一遍
    // 配置文件：那会让启动路径多加载一次设置，且与界面侧的加载点各写一份容错逻辑。
    //
    // 装配失败只可能是重复装 logger（本进程不会发生），此时降级为"没有日志"继续启动，
    // 绝不能因为日志把应用关在外面。
    //
    // 这里用 `writeln!` 而不是 `eprintln!`：GUI 子系统进程从资源管理器启动时没有
    // 有效的标准错误句柄，`eprintln!` 写入失败会 panic，反而把应用关在门外。
    if let Err(error) = logging::init(logging::resolve_level(LogLevel::default())) {
        let _ = writeln!(
            std::io::stderr(),
            "日志系统装配失败，本次运行只有标准错误输出，原因: {error}"
        );
    }
    if pty_broker::run_if_requested()? {
        return Ok(());
    }
    if mcp_stdio::run_if_requested()? {
        return Ok(());
    }

    let startup = startup_request();

    // 深链与单实例判定早于一切重量级初始化（钥匙串走 D-Bus 可能挂起秒级）：
    // 已有实例在跑时本进程只负责转交请求，不该建立存储、控制器与窗口。
    // `None` 即"请求已交接"，进程直接退出。
    let Some(primary) = deep_link::acquire_primary(&startup)? else {
        log::info!("唤起请求已转交给正在运行的实例，本次启动结束");
        return Ok(());
    };

    // 启动健康自检必须晚于单实例判定：被转交的第二个进程不是一次真实启动，
    // 若在这里累加崩溃计数，正常的多开唤起也会被误判成连续崩溃。
    // 自检只读写可执行文件旁的更新状态标记，失败只告警，不能把用户关在门外。
    match transom_updater::check_and_recover_on_startup() {
        Ok(transom_updater::RecoveryStatus::Normal) => {
            log::debug!("自更新启动自检通过，没有待确认的升级");
        }
        Ok(transom_updater::RecoveryStatus::PendingConfirmation { attempts }) => {
            log::info!("新版本处于健康观察期，当前为第 {attempts} 次启动尝试");
        }
        Ok(transom_updater::RecoveryStatus::RolledBack { from_version }) => {
            log::warn!("新版本 {from_version} 连续启动失败，已自动回滚到上一稳定版本");
        }
        Err(error) => {
            log::warn!("自更新启动自检失败，继续以当前版本启动: {error}");
        }
        _ => {
            log::debug!("自更新启动自检返回未知状态，按正常启动处理");
        }
    }

    let storage = transom_store::StorageService::open_default()?;
    let storage_shutdown = storage.clone();
    let serial_ports: Arc<dyn SerialPortProvider> = Arc::new(SystemSerialPortProvider);
    let controller = Controller::start(ControllerStores {
        known_hosts: storage.known_hosts.clone(),
        secrets: storage.secret_store.clone(),
        session_store: storage.session_store.clone(),
        settings_store: storage.settings_store.clone(),
        backup: storage.backup.clone(),
        git_projects: storage.git_projects.clone(),
        api_projects: storage.api_projects.clone(),
        shelf_store: storage.shelf_store.clone(),
        sync_state: storage.sync_state.clone(),
        ai_store: storage.ai_store.clone(),
        runtime_paths: storage.runtime_paths.clone(),
    })?;
    let api_http = controller.api_http();
    let api_ws = transom_api::ApiWebSocketService::new(controller.runtime().handle().clone());

    // 监听句柄保留在此直到进程结束：随控制器停机，不做脱缰派生。
    let _deep_link = primary.serve(controller.runtime(), controller.event_sender());

    deliver_startup_requests(&controller, startup);

    let services = transom_ui::UiServices {
        session_store: storage.session_store,
        settings_store: storage.settings_store,
        secret_store: storage.secret_store,
        known_hosts: storage.known_hosts,
        serial_ports,
        backup: storage.backup,
        history: storage.history,
        git_projects: storage.git_projects,
        api_projects: storage.api_projects,
        ai_store: storage.ai_store,
        sync_history: storage.sync_history,
        theme_assets: storage.theme_assets,
        compose_assets: storage.compose_assets,
        recording_assets: storage.recording_assets,
        audit_assets: storage.audit_assets,
        runtime_paths: storage.runtime_paths,
        api_http,
        api_ws,
        command_tx: controller.command_sender(),
        event_rx: controller.event_receiver(),
        event_tx: controller.event_sender(),
    };

    let ui_result = transom_ui::run(services);
    // 优雅停机：控制平面断开全部远端、停止转发并限时收尾，随后关闭运行时。
    // 不能直接 drop：那会让收尾任务随运行时取消，远端收不到 DISCONNECT。
    controller.shutdown();
    storage_shutdown.shutdown();
    let restart_requested = ui_result?;
    // 更新安装完成后用户点了"立即重启"：此时旧进程的资源已经收尾，
    // 再拉起当前可执行文件的新进程并退出本进程。
    if restart_requested && let Err(error) = transom_updater::restart_current_process() {
        log::error!("更新已安装，但自动重启失败，请手动重新打开应用: {error}");
    }
    Ok(())
}

/// 启动参数解析出的唤起请求（`ssh://` 地址 + 可选目录）。
///
/// macOS 的 URL 由 LaunchServices 通过 `on_open_urls` 投递，不能再从 argv
/// 接管同一条地址；Linux/Windows 则从启动参数解析深链与目录/命令请求。
fn startup_request() -> StartupRequest {
    #[cfg(not(target_os = "macos"))]
    {
        deep_link::request_from_args(std::env::args())
    }
    #[cfg(target_os = "macos")]
    {
        deep_link::LaunchRequest::default()
    }
}

/// 跨平台统一的启动请求形态。
type StartupRequest = deep_link::LaunchRequest;

impl StartupRequest {
    /// 把冷启动请求按到达顺序展开成事件，与运行期唤起共用同一条投递路径：
    /// 界面事件泵启动后顺序消费，不必为"带参数启动"另开入口。
    fn into_events(self) -> Vec<AppEvent> {
        let mut events: Vec<AppEvent> = self
            .urls
            .into_iter()
            .map(|url| AppEvent::DeepLink {
                request: DeepLinkRequest::Ssh { url },
            })
            .collect();
        if let Some(command) = self.command {
            // 命令请求自带可选目录：整条请求只开一个标签，不能再单独发 Dir。
            events.push(AppEvent::DeepLink {
                request: DeepLinkRequest::Exec {
                    command,
                    dir: self.dir,
                },
            });
        } else if let Some(path) = self.dir {
            events.push(AppEvent::DeepLink {
                request: DeepLinkRequest::Dir { path },
            });
        }
        events
    }
}

/// 把冷启动带来的请求投进事件总线。
fn deliver_startup_requests(controller: &Controller, startup: StartupRequest) {
    let event_tx = controller.event_sender();
    for event in startup.into_events() {
        if let Err(error) = event_tx.try_send(event) {
            log::error!("启动参数中的唤起请求未能投递，已丢弃，原因: {error}");
        }
    }
}
