//! 用户配置目录约定：全部落盘文件与资源目录的唯一来源。
//!
//! 为什么放 core：路径约定是跨 crate 契约（store 落盘、ui 读主题目录、应用
//! 组装都要用），store 侧重持久化实现，core 才是共同依赖的最底层。

use directories::{BaseDirs, UserDirs};
use std::path::{Path, PathBuf};

/// 应用桌面标识（reverse-DNS）。
///
/// WM_CLASS、.desktop 文件名与 `StartupWMClass` 必须逐字一致，否则任务栏
/// 分组与 `ssh://` 处理程序回指都会失效，所以只在这里定义一次。
pub const APP_ID: &str = "com.github.mangerle.transom";

/// 应用配置根目录；无法定位用户目录时退回当前目录下的 `.transom`。
pub fn config_dir() -> PathBuf {
    BaseDirs::new()
        .map(|dirs| dirs.config_dir().join("transom"))
        .unwrap_or_else(|| PathBuf::from(".transom"))
}

pub fn known_hosts_path() -> PathBuf {
    config_dir().join("known_hosts.json")
}

pub fn sessions_path() -> PathBuf {
    config_dir().join("sessions.json")
}

pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

/// Git 项目列表文件。
///
/// 为什么单独成文件：里面是本机绝对路径，不参与会话目录的备份与三路合并
/// （见 `transom_core::GitProjectStore` 的说明），混进 sessions.json 会让
/// 同步把失效路径推到另一台机器。
pub fn git_projects_path() -> PathBuf {
    config_dir().join("git_projects.json")
}

/// 桌面端 API 客户端项目文件。
///
/// 与会话目录分开：API 项目由 Transom 自己维护，不参与 SSH 会话目录的备份与
/// 三路合并，避免把本地接口定义错误地带到另一台机器。
pub fn api_projects_path() -> PathBuf {
    config_dir().join("api_projects.json")
}

/// 离线 Git 搁置集（Shelf）存放目录。
pub fn shelf_dir() -> PathBuf {
    config_dir().join("shelf")
}

/// 运行期私有目录（XDG runtime），存放只在进程存活期间有意义的文件。
///
/// 为什么与配置目录分开：套接字这类 IPC 端点不该被备份/同步波及，且
/// XDG_RUNTIME_DIR 是用户私有、会话结束即回收的 tmpfs；环境变量缺失时
/// （非桌面会话、容器）退回配置目录，功能不受影响。仅本模块内部使用，
/// 对外只暴露具体端点路径。
fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| dir.join("transom"))
        .unwrap_or_else(config_dir)
}

/// 判断给定的可执行文件路径是否属于开发或构建产物（如位于 Cargo target 目录、临时构建目录或开启了 debug_assertions）。
///
/// 设计原理（Why）：开发调试期间（如 `cargo run` 或 `cargo run --release`），二进制
/// 产物运行在源码工程的 `target/` 目录下。若在此时触发系统级/用户级的桌面集成注册，
/// 会将宿主机的默认终端快捷方式和桌面入口覆盖为开发中的 debug/release 产物，破坏
/// 本地正式安装版本的正常使用。通过此函数统一识别开发态，避免对宿主机环境的意外污染。
pub fn is_dev_exe(exe: &Path) -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    exe.components().any(|component| {
        let name = component.as_os_str();
        name == "target" || name == ".cargo"
    })
}

/// 判断当前运行的进程是否为开发态二进制。
pub fn is_current_exe_dev() -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    std::env::current_exe()
        .map(|exe| is_dev_exe(&exe))
        .unwrap_or(false)
}

/// 单实例深链套接字路径；后启动的进程把 `ssh://` 地址写入这里转交给
/// 已运行实例。放在运行期目录并配合 0700 目录权限，天然限定同用户访问。
///
/// 开发态与正式安装态使用不同的套接字文件名（`transom-dev.sock` 与 `transom.sock`），
/// 确保开发者在本地调试开发版时不会抢占或干扰正在运行的正式版。
pub fn instance_socket_path() -> PathBuf {
    let socket_name = if is_current_exe_dev() {
        "transom-dev.sock"
    } else {
        "transom.sock"
    };
    runtime_dir().join(socket_name)
}

/// 本地反向 MCP 服务套接字路径；位于运行期私有目录（`XDG_RUNTIME_DIR`），
/// 避免被配置备份与云同步波及。
pub fn mcp_socket_path() -> PathBuf {
    let socket_name = if is_current_exe_dev() {
        "mcp-dev.sock"
    } else {
        "mcp.sock"
    };
    runtime_dir().join(socket_name)
}

/// 用户自定义 UI 主题目录；放入 gpui-kit ThemeConfig 格式的 JSON 即可在设置
/// 页选用。内置主题也以此目录下的受管文件形式存在（应用启动时维护，顶层
/// author 为 "transom"），热重载时与用户主题走同一套目录重建语义；自定义
/// 主题请使用不同文件名，避免被应用维护的内置文件覆盖。
pub fn themes_dir() -> PathBuf {
    config_dir().join("themes")
}

/// 命令历史文件；记录采集到的命令行，供输入时弹出建议。
pub fn history_path() -> PathBuf {
    config_dir().join("history.json")
}

/// 会话审计日志目录；每个连接建立时开一个文件，落的是原始终端输出字节流。
pub fn audit_dir() -> PathBuf {
    config_dir().join("audit")
}

/// 会话交互脚本录制目录（.cast 文件保存目录）。
pub fn recordings_dir() -> PathBuf {
    config_dir().join("recordings")
}

/// 应用托管的 Compose YAML 目录。
///
/// 新建与导入的编排文件统一落在这里，便于备份、排查与右键编辑；用户原始
/// 工作目录中的文件不搬迁，已有项目仍按 Docker 标签记录的路径打开。
pub fn compose_dir() -> PathBuf {
    config_dir().join("compose")
}

/// 应用运行日志目录。
///
/// 为什么与审计目录分开：审计落的是远端屏幕原始字节（含口令回显，默认关闭、
/// 用户自行清理），运行日志是应用自身的诊断轨迹（不含凭证，按大小自动轮转）。
/// 混在一个目录里会让"把日志发给开发者排查"这件事顺手泄露审计内容。
pub fn log_dir() -> PathBuf {
    config_dir().join("logs")
}

/// 主日志文件路径（轮转出的历史份在其后追加 `.1`..`.N`）。
pub fn log_file_path() -> PathBuf {
    log_dir().join("transom.log")
}

/// 第 `index` 份轮转历史文件（`1` 最新，数字越大越旧）。
///
/// 命名规则放在这里而不是应用侧：写入器轮转与设置页清理都必须按同一套名字找
/// 文件，两处各拼一遍迟早对不上，清理按钮就会删不掉文件还以为删了。
pub fn log_backup_path(index: usize) -> PathBuf {
    rotated_backup_path(&log_file_path(), index)
}

/// 给定主日志文件路径，推出第 `index` 份轮转备份的路径（同级目录加 `.N` 后缀）。
pub fn rotated_backup_path(log_path: &Path, index: usize) -> PathBuf {
    let name = format!(
        "{}.{index}",
        log_path.file_name().unwrap_or_default().to_string_lossy()
    );
    match log_path.parent() {
        Some(dir) => dir.join(name),
        None => PathBuf::from(name),
    }
}

/// 清洗用于文件名的会话标签：只保留安全字符，杜绝路径穿越。
///
/// 为什么必须清洗：审计文件名取自用户可编辑的会话名（导入的 SSH config、
/// 云端同步下来的目录都可能带 `../`、`/`、控制字符），拼接前不洗就等于把
/// 任意文件写入交给了一份配置文件。
///
/// 规则：允许 ASCII 字母数字与 `._-`，其余（含空格、斜杠、非 ASCII）替换为
/// `_`，连续下划线折叠，首尾点号去掉（`.`/`..` 与以点开头的隐藏名都不合适），
/// 超过 64 字节截断；结果为空时回落到 `session`。
pub fn sanitize_audit_label(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(64));
    let mut last_was_underscore = false;
    for ch in input.chars() {
        let safe = ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-');
        if !safe || out.len() >= 64 {
            if !last_was_underscore && !out.is_empty() {
                out.push('_');
                last_was_underscore = true;
            }
            continue;
        }
        out.push(ch);
        last_was_underscore = false;
    }
    let trimmed = out.trim_matches(|c| c == '_' || c == '.').to_string();
    if trimmed.is_empty() {
        return "session".to_string();
    }
    trimmed
}

/// ZMODEM 下载的默认目录：系统下载目录（XDG 配置感知），缺失时退回用户
/// 主目录，再退回当前目录。用户显式配置的目录优先级更高（见
/// `ZmodemSettings::resolved_download_dir`），这里只提供兜底值。
pub fn default_download_dir() -> PathBuf {
    UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(PathBuf::from))
        .or_else(|| {
            BaseDirs::new().map(|dirs| {
                let home = dirs.home_dir().to_path_buf();
                home.join("Downloads")
            })
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 返回当前用户家目录（无法获取时返回 `None`）。
pub fn home_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

/// 默认 OpenSSH 密钥目录（`~/.ssh`），无法定位家目录时退回相对 `.ssh`。
pub fn default_ssh_dir() -> PathBuf {
    home_dir()
        .map(|home| home.join(".ssh"))
        .unwrap_or_else(|| PathBuf::from(".ssh"))
}

/// 默认 OpenSSH 客户端配置文件路径（`~/.ssh/config`）。
pub fn ssh_config_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh").join("config"))
}

/// 展开 `~` 与 `~/` 前缀，方便按 OpenSSH/Shell 习惯解析用户输入的路径。
pub fn expand_home(input: &str) -> PathBuf {
    let input = input.trim();
    let Some(home) = home_dir() else {
        return PathBuf::from(input);
    };
    if input == "~" {
        return home;
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_dev_exe_identifies_target_paths() {
        assert!(is_dev_exe(Path::new(
            "/home/user/project/target/debug/transom"
        )));
        assert!(is_dev_exe(Path::new(
            "/home/user/project/target/release/transom"
        )));
        assert!(is_dev_exe(Path::new("/home/user/.cargo/bin/transom")));
    }

    #[test]
    fn test_instance_socket_path_not_empty() {
        let socket = instance_socket_path();
        let filename = socket.file_name().and_then(|n| n.to_str()).unwrap_or("");
        assert!(filename.ends_with(".sock"));
    }
}
