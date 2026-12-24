//! 串口、Telnet、本地 Shell 连接契约与连接总枚举。

use super::ssh::{AuthMethod, SessionOptions, SshConnection};
use crate::model::container::ContainerEngineProfile;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LocalConnection {
    pub shell: Option<String>,
    /// Shell 固定启动参数；与 `shell` 一起构成可复现的本地终端入口。
    #[serde(default)]
    pub shell_args: Vec<String>,
    /// Windows 上通过提权 PTY 代理把该 Shell 放进当前 Transom 标签运行。
    #[serde(default)]
    pub run_as_admin: bool,
    pub working_dir: Option<PathBuf>,
    /// 启动后直接执行的命令（`X-TerminalArgExec` / `-e <命令>`）。
    ///
    /// `None` 表示打开交互式 Shell；`Some(argv)` 表示在 PTY 里直接执行该
    /// 程序，argv 原样传递、不经过 Shell 拼串——launcher 已完成分词，再拼
    /// 一次会破坏含空格与引号的参数。一次性启动请求不会落盘，只有会话表单
    /// 保存的本地会话才可能长期携带它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// 附加环境变量字典；启动时注入到子进程环境中。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl LocalConnection {
    pub fn new() -> Self {
        Self::default()
    }

    /// 将多行 `KEY=VALUE` 文本解析为环境变量字典。
    pub fn env_from_multiline(text: &str) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((key, value)) = trimmed.split_once('=') {
                let k = key.trim().to_string();
                let v = value.trim().to_string();
                if !k.is_empty() {
                    map.insert(k, v);
                }
            }
        }
        map
    }

    /// 将环境变量字典转换为多行 `KEY=VALUE` 文本。
    pub fn env_to_multiline(&self) -> String {
        self.env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Connection {
    Ssh(SshConnection),
    Local(LocalConnection),
    Serial(SerialConnection),
    Telnet(TelnetConnection),
    Mosh(MoshConnection),
    /// FTP/FTPS 文件传输会话：不产生终端，连接成功后直接打开文件面板。
    Ftp(FtpConnection),
    /// 容器引擎管理工作区：打开的是三栏管理页，不建立终端连接。
    ContainerEngine(ContainerEngineProfile),
    /// RDP 远程桌面连接会话：打开远程图形桌面视图。
    Rdp(RdpConnection),
}

/// Mosh（Mobile Shell）连接参数。
///
/// 核心特性：
/// 1. 引导阶段：通过 SSH 连接在远端启动 `mosh-server`；
/// 2. 漫游阶段：基于 UDP 与状态同步协议（SSP），在网络漫游切换与高丢包弱网下保持终端不中断并即时回显。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MoshConnection {
    /// 目标主机地址（域名或 IP）。
    pub host: String,
    /// 用于引导 mosh-server 的 SSH 端口，默认 22。
    #[serde(default = "default_mosh_ssh_port")]
    pub ssh_port: u16,
    /// 登录用户名。
    pub username: String,
    /// 远端 mosh-server UDP 端口；若为 None 则由远端自动分配（默认 60000-61000 范围）。
    #[serde(default)]
    pub server_port: Option<u16>,
    /// 远端 mosh-server 执行路径，默认 "mosh-server"。
    #[serde(default = "default_mosh_server_path")]
    pub server_path: String,
    /// SSH 引导认证方式。
    pub auth: AuthMethod,
    /// SSH 引导连接选项。
    #[serde(default)]
    pub options: SessionOptions,
}

fn default_mosh_ssh_port() -> u16 {
    22
}

fn default_mosh_server_path() -> String {
    "mosh-server".to_string()
}

impl MoshConnection {
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            ssh_port: 22,
            username: username.into(),
            server_port: None,
            server_path: default_mosh_server_path(),
            auth: AuthMethod::Agent,
            options: SessionOptions::default(),
        }
    }
}

/// 串口连接参数，默认 115200 8N1、无流控。
///
/// 数据位、校验位、停止位与流控使用枚举而非裸整数，使非法组合在反序列化
/// 阶段即被拒绝；波特率保留为 `u32`，以支持厂商自定义的非标准速率。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialConnection {
    pub port: String,
    pub baud_rate: u32,
    #[serde(default)]
    pub data_bits: SerialDataBits,
    #[serde(default)]
    pub parity: SerialParity,
    #[serde(default)]
    pub stop_bits: SerialStopBits,
    #[serde(default)]
    pub flow_control: SerialFlowControl,
}

impl SerialConnection {
    pub fn new(port: impl Into<String>, baud_rate: u32) -> Self {
        Self {
            port: port.into(),
            baud_rate,
            ..Self::default()
        }
    }
}

impl Default for SerialConnection {
    fn default() -> Self {
        Self {
            port: String::new(),
            baud_rate: 115_200,
            data_bits: SerialDataBits::Eight,
            parity: SerialParity::None,
            stop_bits: SerialStopBits::One,
            flow_control: SerialFlowControl::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SerialDataBits {
    Five,
    Six,
    Seven,
    #[default]
    Eight,
}

impl SerialDataBits {
    pub const ALL: [Self; 4] = [Self::Five, Self::Six, Self::Seven, Self::Eight];

    pub fn bits(self) -> u8 {
        match self {
            Self::Five => 5,
            Self::Six => 6,
            Self::Seven => 7,
            Self::Eight => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SerialParity {
    #[default]
    None,
    Odd,
    Even,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SerialStopBits {
    #[default]
    One,
    Two,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SerialFlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

/// Telnet 字符编码；决定输出与输入两个方向的字节流转码目标。
///
/// 国内部分老网络设备与 BBS 站点使用 GBK/Big5，直连会乱码；转码在传输边界
/// 一次完成，终端仿真层始终只处理 UTF-8 字节流。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Gbk,
    Big5,
}

/// Telnet 连接参数；协议无内建认证，登录交由终端内交互完成。
///
/// 端口默认 23；编码与选项均可缺省，老会话文件按默认值降级。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelnetConnection {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub encoding: TextEncoding,
    #[serde(default)]
    pub options: TelnetOptions,
}

impl TelnetConnection {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 23,
            encoding: TextEncoding::default(),
            options: TelnetOptions::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelnetOptions {
    pub connect_timeout_secs: u64,
    /// `0` disables keepalive NOP messages.
    pub keepalive_secs: u64,
    /// 意外断线后自动重连（与 SSH 相同的退避策略）。
    /// 老会话文件没有该字段，按关闭降级。
    #[serde(default)]
    pub auto_reconnect: bool,
}

impl Default for TelnetOptions {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 15,
            keepalive_secs: 0,
            auto_reconnect: false,
        }
    }
}

/// FTP 会话的传输安全模式。
///
/// 只提供明文与显式 TLS（`AUTH TLS`）两档：显式 TLS 在标准 21 端口上协商升级，
/// 是 FTPS 的事实主流部署形态；隐式 TLS（990 端口直连加密）属于历史遗留，
/// 当前不表示，避免出现"连了但握手语义不明"的中间态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FtpSecurity {
    #[default]
    Plain,
    /// 连接后先发 `AUTH TLS` 升级为加密通道，再进行认证。
    ExplicitTls,
}

/// FTP 连接参数；密码不入模型，与 SSH 密码同机制存放在系统钥匙串。
///
/// 端口默认 21，被动模式默认开启（客户端侧网络环境多样，主动模式只在
/// 服务端明确要求时手动切换）；全部字段可缺省，老会话文件按默认值降级。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FtpConnection {
    pub host: String,
    pub port: u16,
    /// 登录用户名；匿名访问由用户显式填写 `anonymous`，不做隐式推断。
    pub username: String,
    #[serde(default)]
    pub security: FtpSecurity,
    #[serde(default = "default_ftp_passive")]
    pub passive: bool,
}

fn default_ftp_passive() -> bool {
    true
}

impl FtpConnection {
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 21,
            username: username.into(),
            security: FtpSecurity::default(),
            passive: default_ftp_passive(),
        }
    }
}

/// RDP（远程桌面协议）安全层模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RdpSecurity {
    /// 自动协商（优先 NLA/CredSSP，协商失败时降级至 TLS 或标准 RDP）。
    #[default]
    Negotiate,
    /// 强制网络级别身份验证（NLA / CredSSP）。
    Nla,
    /// 仅使用 TLS 加密传输。
    Tls,
    /// 传统 RDP 原生加密（无 TLS）。
    Rdp,
}

/// RDP 桌面显示色深。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RdpColorDepth {
    /// 32 位真彩色（支持 Alpha 与丰富平滑渐变）。
    #[default]
    Depth32,
    /// 24 位真彩色。
    Depth24,
    /// 16 位高彩色（弱网优化档）。
    Depth16,
}

/// RDP 体验与性能调优档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RdpPerformance {
    /// 局域网体验：开启字体平滑、桌面合成与视觉特效。
    #[default]
    Lan,
    /// 宽带体验：开启字体平滑，禁用非必要桌面特效。
    Broadband,
    /// 广域网/弱网体验：禁用平滑、壁纸与动画，以低延迟优先。
    Wan,
}

/// RDP 初始桌面分辨率（宽高像素）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpDesktopSize {
    pub width: u16,
    pub height: u16,
}

/// RDP 音频播放模式（向后兼容旧版 `audio: bool` 字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RdpAudioMode {
    /// 重定向音频到客户端本地播放。
    #[default]
    Client,
    /// 将音频保留在远端主机播放。
    Server,
    /// 完全禁用音频播放。
    Disabled,
}

/// RDP 远程桌面连接参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RdpConnection {
    /// 远端主机地址（域名或 IP）。
    pub host: String,
    /// RDP 服务端口，默认 3389。
    #[serde(default = "default_rdp_port")]
    pub port: u16,
    /// 登录用户名。
    pub username: String,
    /// Windows 认证域名（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// 安全协商模式。
    #[serde(default)]
    pub security: RdpSecurity,
    /// 显示色深。
    #[serde(default)]
    pub color_depth: RdpColorDepth,
    /// 性能与画质调优。
    #[serde(default)]
    pub performance: RdpPerformance,
    /// 是否启用远端声音本地播放（保留用于旧版配置向后兼容，实际生效模式由 [`Self::effective_audio_mode`] 决定）。
    #[serde(default = "default_true")]
    pub audio: bool,
    /// 音频播放模式（`None` 时根据旧版 `audio` 布尔字段推断为 `Client` 或 `Disabled`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mode: Option<RdpAudioMode>,
    /// 是否启用受限管理模式（Restricted Admin Mode，不向远端委托凭据，与 Remote Credential Guard 互斥）。
    #[serde(default)]
    pub restricted_admin: bool,
    /// 是否启用实验性 Remote Credential Guard（基于 Kerberos，不向远端委托凭据，与受限管理模式互斥）。
    #[serde(default)]
    pub remote_guard: bool,
    /// 是否启用双向文本剪贴板同步。
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// 预留字段：是否启用双向剪贴板文件流复制（当前版本仅支持文本剪贴板，保留用于配置向后兼容）。
    #[serde(default = "default_true")]
    pub file_copy: bool,
    /// 动态分辨率调整（跟随视口窗格缩放自适应重设）。
    #[serde(default = "default_true")]
    pub dynamic_resolution: bool,
    /// 自定义初始固定分辨率（`None` 表示跟随本地窗口大小）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_size: Option<RdpDesktopSize>,
    /// 本地共享目录路径（启用 `rdpdr` 通道将该目录映射为远端网络驱动器）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_dir: Option<String>,
}

fn default_rdp_port() -> u16 {
    3389
}

fn default_true() -> bool {
    true
}

impl RdpConnection {
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: default_rdp_port(),
            username: username.into(),
            domain: None,
            security: RdpSecurity::default(),
            color_depth: RdpColorDepth::default(),
            performance: RdpPerformance::default(),
            audio: true,
            audio_mode: Some(RdpAudioMode::Client),
            restricted_admin: false,
            remote_guard: false,
            clipboard: true,
            file_copy: true,
            dynamic_resolution: true,
            desktop_size: None,
            shared_dir: None,
        }
    }

    /// 返回当前生效的音频播放模式（优先取 `audio_mode`，未配置时回落旧版 `audio` 字段）。
    pub fn effective_audio_mode(&self) -> RdpAudioMode {
        self.audio_mode.unwrap_or(if self.audio {
            RdpAudioMode::Client
        } else {
            RdpAudioMode::Disabled
        })
    }
}
