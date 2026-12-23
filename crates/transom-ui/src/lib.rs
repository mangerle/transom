//! GPUI 桌面端应用程序外壳、视图组件、国际化与快捷键绑定。
#![recursion_limit = "256"]
rust_i18n::i18n!("../../locales", fallback = "en");

/// 应用展示元数据。构建期由 cargo 注入版本号，状态栏兜底文案与设置"关于"页共用
/// 这一份，避免版本号与仓库地址散落到多处硬编码后各自漂移。
pub(crate) const APP_NAME: &str = "Transom";
pub(crate) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const APP_LICENSE: &str = env!("CARGO_PKG_LICENSE");
pub(crate) const APP_REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub(crate) const APP_AUTHORS: &str = "wangle";

mod app;
mod app_assets;
mod brand;
mod bundled_fonts;
pub(crate) mod divider {
    pub(crate) use transom_ui_kit::divider::*;
}

pub(crate) mod format {
    pub(crate) use transom_ui_kit::format::*;
}

pub(crate) mod file_dialog;

mod i18n;
mod keymap;
mod palette;
pub(crate) mod search;
mod theme;
mod widgets;
mod window_appearance;

pub(crate) use app::AppShell;
pub use app::workspace::WorkspaceState;
pub(crate) use app::{
    activity_bar, ai, api_client, audit, audit_viewer, backup, batch, broadcast, cast_player,
    cast_player_io, chrome, cloud_sync, command_palette, connection, container, dialog_host,
    diff_pane, diff_viewer, editor, forward, git, identity, keys, monitor, notify, pane_tree,
    performance, probe, rdp, record, session_appearance, session_form, settings, sftp, shortcuts,
    sidebar, snippets, sparkline, split, startup, status_bar, terminal_search, tiling,
    trigger_panel, window_state, workspace, zmodem,
};

use app_assets::AppAssets;
use gpui_kit::component as gpui_component;
use gpui_kit::*;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use transom_api::{ApiHttpService, ApiProjectStore, ApiWebSocketService};
use transom_core::{
    AppCommand, AppEvent, AppSettings, BackupService, KnownHostsStore, LogLevel, SecretStore,
    SerialPortProvider, SessionStore, SettingsStore,
};

#[derive(Clone)]
pub struct UiServices {
    pub session_store: Arc<dyn SessionStore>,
    pub settings_store: Arc<dyn SettingsStore>,
    pub secret_store: Arc<dyn SecretStore>,
    pub known_hosts: Arc<dyn KnownHostsStore>,
    pub serial_ports: Arc<dyn SerialPortProvider>,
    pub backup: Arc<dyn BackupService>,
    /// 命令历史读写（独立于会话目录的一份本地文件）。
    pub history: Arc<dyn transom_core::HistoryStore>,
    pub git_projects: Arc<dyn transom_core::GitProjectStore>,
    /// API 项目本地登记表；实现位于 `transom-store`。
    pub api_projects: Arc<dyn ApiProjectStore>,
    /// AI 助手本地配置、会话与记忆存储。
    pub ai_store: Arc<transom_store::AiStore>,
    /// 云同步历史持久化存储。
    pub sync_history: Arc<dyn transom_store::SyncHistoryRepository>,
    /// 用户主题资产仓储。
    pub theme_assets: Arc<dyn transom_store::ThemeRepository>,
    /// 受管 Compose YAML 资产仓储。
    pub compose_assets: Arc<dyn transom_store::ComposeRepository>,
    /// 会话录制（`.cast`）资产仓储。
    pub recording_assets: Arc<dyn transom_store::RecordingRepository>,
    /// 会话审计目录资产仓储。
    pub audit_assets: Arc<dyn transom_store::AuditRepository>,
    /// 受管运行期与资产目录路径集合。
    pub runtime_paths: transom_store::RuntimePaths,
    /// 全局 API HTTP 客户端；连接池随应用进程复用。
    pub api_http: ApiHttpService,
    /// 全局 API WebSocket 连接服务。
    pub api_ws: ApiWebSocketService,
    pub command_tx: flume::Sender<AppCommand>,
    pub event_rx: flume::Receiver<AppEvent>,
    /// 平台 URL 回调与深链任务共用的应用事件发送端。
    pub event_tx: flume::Sender<AppEvent>,
}

/// 主界面启动失败。
#[derive(Debug, thiserror::Error)]
pub enum UiRunError {
    #[error("创建主应用窗口失败，原因: {reason}")]
    OpenWindow { reason: String },
}

/// 全局运行期路径配置（由启动装配注入，供设置页与子实体读取）。
pub(crate) struct UiRuntimePaths(pub(crate) transom_store::RuntimePaths);

impl gpui::Global for UiRuntimePaths {}

/// 启动 GPUI 主循环，并返回是否需要在退出后重启进程。
///
/// # Errors
/// 主窗口无法创建时返回 [`UiRunError::OpenWindow`]；调用方应在控制器完成
/// 优雅停机后再将错误向上传播。
pub fn run(services: UiServices) -> Result<bool, UiRunError> {
    // 关于页安装完成后只置位本标志并退出事件循环；真正拉起新进程由 `main`
    // 在控制器优雅停机之后执行，避免 SSH 连接与审计写入被直接截断。
    let restart_requested = Arc::new(AtomicBool::new(false));
    // 设置文件读不出来时不能把用户关在外面：按默认值起界面，但一定要在日志里留痕，
    // 否则"设置莫名其妙回到默认"这类报障完全没有线索可查。
    let mut settings = match services.settings_store.load() {
        Ok(settings) => settings,
        Err(error) => {
            log::error!("读取设置失败，本次启动按默认配置运行，原因: {error}");
            AppSettings::default()
        }
    };
    // 旧版本把镜像仓库密码明文写在 settings.json；启动时迁移到钥匙串，
    // 并把清理后的设置重新落盘。失败只告警，不阻断应用启动。
    if transom_store::hydrate_registry_passwords(&mut settings, services.secret_store.as_ref())
        && let Err(error) = services.settings_store.save(&settings)
    {
        log::warn!("镜像仓库密码迁移后保存设置失败，原因: {error}");
    }
    let language = i18n::resolve_language(&settings.language);
    reassert_default_terminal(&settings);
    reassert_uri_handler();
    // Git 配置的写入权归控制平面：这里只投递一次配置命令，避免界面直接改
    // transom-git 的进程级静态。命令与后续 Git 命令共用同一条有界通道，
    // 顺序由通道保证，窗口打开前配置已就位。
    if let Err(error) = services.command_tx.try_send(
        transom_core::GitCommand::Configure {
            program: settings.git.executable_path.clone(),
            author_name: settings.git.author_name.clone(),
            author_email: settings.git.author_email.clone(),
        }
        .into(),
    ) {
        log::warn!("启动时投递 Git 配置命令失败，将使用默认配置，原因: {error}");
    }
    // 应用装配日志时还不知道配置值，这里补上用户设的级别。
    //
    // 环境变量仍然优先：报障场景下 `TRANSOM_LOG=debug` 必须能盖过配置里的 `info`，
    // 否则用户改一次配置就把现场冲掉了。设置页里显式改级别走的是另一条路径
    // （直接 `log::set_max_level`），代表用户最新意图，不再被环境变量否决。
    log::set_max_level(
        LogLevel::from_env()
            .unwrap_or(settings.logs.level)
            .to_filter(),
    );

    let restart_flag = restart_requested.clone();
    let window_error = Arc::new(Mutex::new(None::<String>));
    let window_error_slot = Arc::clone(&window_error);
    let external_url_tx = services.event_tx.clone();
    let application = application().with_assets(AppAssets);
    application.on_open_urls(move |urls| {
        for url in urls {
            if !transom_core::is_ssh_url(&url) {
                log::warn!("平台传入不支持的深链地址，已拒绝: {url}");
                continue;
            }
            if let Err(error) = external_url_tx.try_send(AppEvent::DeepLink {
                request: transom_core::DeepLinkRequest::Ssh { url },
            }) {
                log::warn!("平台深链地址未能投递到界面事件通道，原因: {error}");
            }
        }
    });
    application.run(move |cx| {
        cx.set_app_identity(transom_platform::paths::APP_ID, APP_NAME);
        rust_i18n::extend!(gpui_component);
        init(cx);
        app_assets::install_icon_resolver(cx);
        bundled_fonts::register(cx);
        gpui_component::set_locale(&language);
        // 主题注入必须晚于 init（注册表/全局 Theme 由它建立）、早于 open_window
        // （首帧即用目标主题渲染，避免启动闪一次默认浅色）。
        cx.set_global(UiRuntimePaths(services.runtime_paths.clone()));
        theme::register_builtin(cx);
        theme::watch_user_dir(cx, services.theme_assets.clone());
        // 窗口外观（整体透明与毛玻璃）同样是全局值，且必须先于主题注入：
        // 主题注入时会按它折算表面色 alpha，顺序反了首帧就是实色。
        window_appearance::apply_window_appearance(&settings.window, cx);
        theme::apply_appearance(&settings.appearance, cx);

        let window_bounds = {
            let width = if settings.window.window_width > 400.0 {
                settings.window.window_width
            } else {
                1280.0
            };
            let height = if settings.window.window_height > 300.0 {
                settings.window.window_height
            } else {
                800.0
            };
            let origin =
                if let (Some(x), Some(y)) = (settings.window.window_x, settings.window.window_y) {
                    point(px(x), px(y))
                } else {
                    point(px(80.0), px(80.0))
                };
            let bounds = Bounds {
                origin,
                size: size(px(width), px(height)),
            };
            Some(
                if settings.window.remember_window_bounds && settings.window.window_maximized {
                    WindowBounds::Maximized(bounds)
                } else {
                    WindowBounds::Windowed(bounds)
                },
            )
        };

        // 密度缩放系数：标准档 16px 为 1.0，紧凑档 <1、宽松档 >1。
        let density_scale = settings.appearance.density.font_size() / 16.0;
        let options = WindowOptions {
            // 桌面标识必须通过 WindowOptions 传入，才能在 Wayland 首次 surface.commit()
            // 与 X11 map_window() 之前生效；否则 GNOME Shell 会在 Dock 空白处先闪出
            // 未分组图标，等窗口映射后再跳回 Transom 图标。须与 .desktop 的
            // StartupWMClass 逐字一致。
            app_id: Some(transom_platform::paths::APP_ID.to_owned()),
            window_bounds,
            // 右侧 SFTP/文件面板是固定宽度列，窗口窄到小于各固定列与主面板
            // 最小宽度之和时，面板右边缘（含关闭按钮）会被窗口裁掉。
            // 900x560（标准档）留出默认侧栏 + 主面板最小宽度 + 双栏 SFTP 最小
            // 宽度的余量。布局结构件全部以 rem 表达，最小窗口按密度基准等比
            // 缩放，宽松档下固定 900px 会把这些列挤出窗口。
            window_min_size: Some(size(px(900.0 * density_scale), px(560.0 * density_scale))),
            // 窗口背景按设置处理：透明或毛玻璃。
            window_background: window_appearance::background_appearance(&settings.window),
            // Windows/macOS 默认会再画一条系统标题栏；应用已有基于主题色的
            // 自绘标题栏，必须让系统标题栏透明消失，否则 Windows 会出现上下
            // 两套最小化/最大化/关闭按钮，且上沿颜色由操作系统而不是 Transom
            // 主题决定。Linux 的装饰选择不受该字段影响。
            titlebar: Some(TitlebarOptions {
                title: Some("Transom".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let open_task = open_window(options, cx, move |window, cx| {
            cx.new(move |cx| AppShell::new(window, cx, services, settings, restart_flag))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = open_task.await {
                *window_error_slot.lock() = Some(error.to_string());
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });
    match window_error.lock().take() {
        Some(reason) => Err(UiRunError::OpenWindow { reason }),
        // 安装更新后用户点了"立即重启"：把意图交回 main，由它在控制器优雅停机
        // 之后拉起新进程，而不是在 UI 回调里直接退出。
        None => Ok(restart_requested.load(Ordering::Relaxed)),
    }
}

/// 开关为"开"时校验并（仅在不一致时）重言默认终端注册。
///
/// 设计原理（Why）：注册里的 `Exec` 写的是当前可执行文件绝对路径，构建位置
/// 或安装前缀一变注册就悬空，所以每次启动比对一次；比对是三次小文件读，
/// 漂移才重写，常态启动零写入。放在 `run` 而不是 `main`：这里已经加载过
/// 设置，`main` 侧再读一遍会出现第二个加载点与另一份容错逻辑。
///
/// 失败只降级不阻断启动：桌面集成是可延后的体验，不是主流程前提。
#[cfg(target_os = "linux")]
fn reassert_default_terminal(settings: &AppSettings) {
    if !settings.window.default_terminal {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        log::warn!("无法定位当前可执行文件，默认终端注册校验跳过");
        return;
    };
    if transom_platform::paths::is_dev_exe(&exe) {
        log::debug!(
            "当前运行于开发构建目录，跳过默认终端启动重言，路径: {}",
            exe.display()
        );
        return;
    }
    if transom_desktop::default_terminal_registered(&exe) {
        return;
    }
    match transom_desktop::apply_default_terminal(true) {
        Ok(()) => log::info!("默认终端注册已重言，可执行文件: {}", exe.display()),
        Err(error) => log::warn!("默认终端注册重言失败，桌面入口暂不可用，原因: {error}"),
    }
}

/// 非 Linux 平台没有默认终端规范可对账，开关本身也不在设置页展示。
#[cfg(not(target_os = "linux"))]
fn reassert_default_terminal(_settings: &AppSettings) {}

/// 确保平台安装态已登记 `ssh://` 处理程序候选；只注册候选，不改变默认应用。
fn reassert_uri_handler() {
    let Ok(exe) = std::env::current_exe() else {
        log::warn!("无法定位当前可执行文件，ssh URL Scheme 注册校验跳过");
        return;
    };
    if transom_platform::paths::is_dev_exe(&exe) {
        log::debug!(
            "当前运行于开发构建目录，跳过 ssh URL Scheme 注册，路径: {}",
            exe.display()
        );
        return;
    }
    if let Err(error) = transom_desktop::ensure_uri_handler(&exe) {
        log::warn!("ssh URL Scheme 注册失败，外部链接唤起暂不可用，原因: {error}");
    }
}
