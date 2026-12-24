//! 会话表单核心数据模型与选项类型。

use crate::identity::BuiltIdentity;
use gpui_kit::App;
use gpui_kit::Entity;
use gpui_kit::component::input::{InputState, TextareaState};
use transom_core::{
    AuthMethod, BlockViewOverride, Connection, ForwardRule, FtpSecurity, IdentityId, OutboundProxy,
    RdpAudioMode, RdpColorDepth, RdpPerformance, RdpSecurity, SecretKind, SerialDataBits,
    SerialFlowControl, SerialParity, SerialPortDescriptor, SerialStopBits, Session, SessionColor,
    SessionIcon, SessionId, TextEncoding,
};
use zeroize::Zeroizing;

/// 外部会话导入来源类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalSessionImportKind {
    XshellFiles,
    XshellFolder,
    MobaXtermFile,
    SshConfig,
}

/// 会话表单交给外壳处理的意图。
///
/// 事件自带全部数据：外壳处理时禁止回读实体，否则会在实体回调期间触发
/// GPUI 的双重租借崩溃。
pub(crate) enum SessionFormEvent {
    /// 校验通过后的构建结果；实体已先关闭再发出本事件。
    Save {
        built: Box<BuiltSession>,
        save_password: bool,
        save_passphrase: bool,
    },
    /// 批量新建模式下校验通过的多个会话构建结果；实体已先关闭再发出本事件。
    SaveBatch {
        items: Vec<BuiltSession>,
        save_password: bool,
        save_passphrase: bool,
    },
    /// 从新建会话表单触发的外部会话导入请求；实体已先关闭再发出本事件。
    ImportExternal { kind: ExternalSessionImportKind },
    /// 删除当前编辑的会话；实体已先关闭再发出本事件。
    Delete { session_id: SessionId },
    /// 文件夹候选被选中；目录默认值由外壳解析后注入。
    SelectFolder { path: String },
    /// 重新枚举系统串口；数据由外壳注入，实体不直接访问系统。
    RefreshSerialPorts,
    /// 内联新建或编辑账户（凭据模板）完成；由外壳写入目录与钥匙串。
    SaveIdentity { built: Box<BuiltIdentity> },
    /// 打开内联账户编辑时请求外壳后台回填已保存的凭据口令。
    PrefillIdentitySecrets {
        id: IdentityId,
        fields: Vec<(SecretKind, Entity<InputState>)>,
    },
}

/// 会话表单左侧分类导航页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SessionFormSection {
    #[default]
    Basic,
    Network,
    Terminal,
    Forward,
    Startup,
}

impl SessionFormSection {
    pub(crate) const ALL: [Self; 5] = [
        Self::Basic,
        Self::Network,
        Self::Terminal,
        Self::Forward,
        Self::Startup,
    ];

    pub(crate) const fn title_key(self) -> &'static str {
        match self {
            Self::Basic => "form.section_basic",
            Self::Network => "form.section_network",
            Self::Terminal => "form.section_terminal",
            Self::Forward => "form.section_forward",
            Self::Startup => "form.section_startup",
        }
    }

    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::Network => "network",
            Self::Terminal => "terminal",
            Self::Forward => "forward",
            Self::Startup => "startup",
        }
    }
}

/// 会话表单内新建转发规则的模式选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SessionForwardKind {
    #[default]
    Local,
    Remote,
    Dynamic,
}

/// 会话表单内端口转发页签的新增规则草稿。
pub(crate) struct SessionForwardDraft {
    pub kind: SessionForwardKind,
    pub name: Entity<InputState>,
    pub bind_host: Entity<InputState>,
    pub bind_port: Entity<InputState>,
    pub target_host: Entity<InputState>,
    pub target_port: Entity<InputState>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthChoice {
    Password,
    PrivateKey,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectionChoice {
    Ssh,
    Local,
    Serial,
    Telnet,
    Mosh,
    Ftp,
    Rdp,
}

/// 会话表单里的出站代理档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyChoice {
    /// 跟随全局偏好设置（会话不落配置）。
    FollowGlobal,
    Direct,
    Socks5,
    Http,
}

/// 会话表单的构造输入。
///
/// 表单需要的目录快照（凭据模板、跳板候选、文件夹）与全局代理说明一起
/// 传入，保证打开表单后不因目录变化而悄悄换选项。
pub(crate) struct SessionFormInit {
    pub base: Option<Session>,
    pub folder_path: Option<String>,
    pub identities: Vec<IdentityOption>,
    pub jump_options: Vec<JumpOption>,
    pub folder_options: Vec<String>,
    /// 全局出站代理，仅用于"跟随全局"的说明文字。
    pub global_proxy: OutboundProxy,
    /// 语义块模式覆盖。
    pub block_view: BlockViewOverride,
}

pub(crate) struct SessionForm {
    pub base: Option<Session>,
    /// 当前选中的左侧分类导航页签。
    pub section: SessionFormSection,
    pub name: Entity<InputState>,
    /// 以 `/` 分隔的文件夹路径，保存时解析为稳定的文件夹节点。
    pub folder_path: Entity<InputState>,
    /// 文件夹候选下拉的展开状态，由 Popover 的受控开关回写；开始键入
    /// 路径时收起（见 `install_session_form`）。
    pub folder_open: bool,
    /// 图标与颜色选择弹层的展开状态。
    pub icon_open: bool,
    /// 可选的文件夹路径清单，供下拉快速选择；不随输入过滤。
    pub folder_options: Vec<String>,
    pub connection: ConnectionChoice,
    /// 新建 SSH 会话时是否启用批量主机模式。
    pub batch_mode: bool,
    pub host: Entity<InputState>,
    /// 批量模式下每行一个主机地址的文本域（支持 `host`、`host:port` 或 `名称 host[:port]`）。
    pub batch_hosts: Entity<TextareaState>,
    pub port: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub key_path: Entity<InputState>,
    /// CA 签发的用户证书路径（`*-cert.pub`），仅密钥认证有意义。
    pub cert_path: Entity<InputState>,
    pub passphrase: Entity<InputState>,
    pub serial_port: Entity<InputState>,
    pub serial_baud: Entity<InputState>,
    pub serial_data_bits: SerialDataBits,
    pub serial_parity: SerialParity,
    pub serial_stop_bits: SerialStopBits,
    pub serial_flow_control: SerialFlowControl,
    pub serial_ports: Vec<SerialPortDescriptor>,
    pub serial_ports_error: Option<String>,
    /// Telnet 字符编码；远端为老设备或 BBS 时选择 GBK/Big5。
    pub telnet_encoding: TextEncoding,
    /// FTP 传输安全档位：明文或显式 TLS（AUTH TLS）。
    pub ftp_security: FtpSecurity,
    /// FTP 数据连接被动模式；客户端侧网络环境默认开启。
    pub ftp_passive: bool,
    /// RDP 认证域名（可选，如 AD 域或工作组）。
    pub rdp_domain: Entity<InputState>,
    /// RDP 安全协议协商模式。
    pub rdp_security: RdpSecurity,
    /// RDP 颜色深度。
    pub rdp_color_depth: RdpColorDepth,
    /// RDP 画质与体验档位。
    pub rdp_performance: RdpPerformance,
    /// RDP 是否启用视口自适应动态分辨率。
    pub rdp_dynamic_resolution: bool,
    /// RDP 固定分辨率宽度（仅非自适应模式生效）。
    pub rdp_width: Entity<InputState>,
    /// RDP 固定分辨率高度（仅非自适应模式生效）。
    pub rdp_height: Entity<InputState>,
    /// RDP 本地共享目录路径（留空不共享）。
    pub rdp_shared_dir: Entity<InputState>,
    /// RDP 音频播放模式（本地/远端/禁用）。
    pub rdp_audio_mode: RdpAudioMode,
    /// RDP 是否启用受限管理模式（与 Remote Credential Guard 互斥）。
    pub rdp_restricted_admin: bool,
    /// RDP 是否启用实验性 Remote Credential Guard（与受限管理模式互斥）。
    pub rdp_remote_guard: bool,
    /// RDP 是否开启剪贴板双向同步。
    pub rdp_clipboard: bool,
    pub startup_commands: Entity<TextareaState>,
    /// 本地终端工作目录
    pub local_working_dir: Entity<InputState>,
    /// 本地终端 Shell 程序路径/名称
    pub local_shell: Entity<InputState>,
    /// 本地终端 Shell 启动参数
    pub local_shell_args: Entity<InputState>,
    /// 本地终端启动执行程序/命令
    pub local_command: Entity<InputState>,
    /// 本地终端 Windows 管理员提权运行
    pub local_run_as_admin: bool,
    /// 本地终端环境变量定义（多行 KEY=VALUE）
    pub local_env: Entity<TextareaState>,
    /// 系统已发现可用的 Shell 候选列表
    pub available_shells: Vec<transom_platform::shell::ShellOption>,
    /// SSH 连接超时（秒）；留空或非法值回退会话存量/默认。
    pub connect_timeout: Entity<InputState>,
    /// SSH keepalive 间隔（秒），0 表示禁用。
    pub keepalive: Entity<InputState>,
    pub auth: AuthChoice,
    pub save_password: bool,
    pub save_passphrase: bool,
    /// 意外断线后自动重连（见 AppShell::schedule_auto_reconnect）。
    pub auto_reconnect: bool,
    /// 启用 SSH Agent 代理转发（对应 ssh -A）。
    pub agent_forward: bool,
    /// 远端 mosh-server 执行路径，默认 "mosh-server"。
    pub mosh_server_path: Entity<InputState>,
    /// 远端 mosh-server UDP 端口，留空由服务端自动分配。
    pub mosh_server_port: Entity<InputState>,
    /// 关机主机的网卡 MAC，供 Wake-on-LAN 使用；留空表示不启用唤醒。
    pub wol_mac: Entity<InputState>,
    /// 可选的凭据模板清单（打开表单时从目录快照而来）。
    pub identities: Vec<IdentityOption>,
    /// 当前选用的凭据模板；`None` 表示用本会话自己的用户名与认证方式。
    pub identity_choice: Option<IdentityId>,
    /// 表单内联添加或编辑账户模板的状态。
    pub identity_edit: Option<crate::identity::IdentityEditState>,
    /// 会话关联的端口转发规则列表。
    pub forwards: Vec<ForwardRule>,
    /// 端口转发页签内的新增规则草稿。
    pub forward_draft: SessionForwardDraft,
    /// 可选的跳板机会话清单（仅 SSH，已排除自身与会成环的候选）。
    pub jump_options: Vec<JumpOption>,
    /// 当前选用的跳板机；`None` 表示直连。
    pub jump_choice: Option<SessionId>,
    /// 出站代理档位；跟随全局时会话不落代理配置。
    pub proxy_choice: ProxyChoice,
    pub proxy_host: Entity<InputState>,
    pub proxy_port: Entity<InputState>,
    pub proxy_username: Entity<InputState>,
    pub proxy_password: Entity<InputState>,
    /// 全局代理快照，用于"跟随全局"的说明文字。
    pub global_proxy: OutboundProxy,
    /// 语义块模式覆盖：跟随全局/强制开启/强制关闭。
    pub block_view: BlockViewOverride,
    /// 会话专属图标；`Auto` 表示按连接类型自动取图标。
    pub icon: SessionIcon,
    /// 会话环境色；`None` 表示不染色。
    pub color: SessionColor,
    pub confirm_delete: bool,
    pub error: Option<String>,
}

impl SessionForm {
    /// 表单全部文本项的当前值，按固定顺序排列。
    ///
    /// 作为脏判定基线：弹窗打开时快照一次，取消时逐项比对。顺序与数量必须
    /// 稳定，所以这里写死字段清单而不是遍历——新增输入框时漏加会让脏判定失真。
    pub(crate) fn text_values(&self, cx: &App) -> Vec<String> {
        let inputs = [
            &self.name,
            &self.folder_path,
            &self.host,
            &self.port,
            &self.username,
            &self.password,
            &self.key_path,
            &self.cert_path,
            &self.passphrase,
            &self.serial_port,
            &self.serial_baud,
            &self.local_working_dir,
            &self.local_shell,
            &self.local_shell_args,
            &self.local_command,
            &self.connect_timeout,
            &self.keepalive,
            &self.mosh_server_path,
            &self.mosh_server_port,
            &self.wol_mac,
            &self.proxy_host,
            &self.proxy_port,
            &self.proxy_username,
        ];
        let mut values: Vec<String> = inputs
            .iter()
            .map(|input| input.read(cx).value().to_string())
            .collect();
        values.push(self.batch_hosts.read(cx).value().to_string());
        values.push(self.startup_commands.read(cx).value().to_string());
        values.push(self.local_env.read(cx).value().to_string());
        values
    }
}

/// 会话表单里的一个凭据模板选项。
///
/// 带上用户名与认证方式是因为选中模板后要用它填进连接参数或打开内联编辑：
/// 表单无法访问目录，让调用方把需要的字段一起给全，比在表单里再查一次目录更直接。
#[derive(Clone)]
pub(crate) struct IdentityOption {
    pub id: IdentityId,
    pub name: String,
    pub username: String,
    pub auth: AuthMethod,
}

/// 会话表单里的一个跳板机选项。
///
/// 带上主机、端口与自身的跳板引用，是为了在表单里就地渲染完整拓扑链
/// （`本机 -> 堡垒机 -> 网关 -> 目标`）；表单不回查目录。
#[derive(Clone)]
pub(crate) struct JumpOption {
    pub id: SessionId,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub jump_session_id: Option<SessionId>,
}

#[derive(Clone)]
pub(crate) struct BuiltSession {
    pub session: Session,
    pub folder_path: Option<String>,
    pub password: Option<Zeroizing<String>>,
    pub key_passphrase: Option<Zeroizing<String>>,
}

/// SSH 连接构建结果，包含需要单独写入密钥环的敏感值。
pub(crate) struct SshConnectionBuild {
    pub connection: Connection,
    pub password: Option<Zeroizing<String>>,
    pub key_passphrase: Option<Zeroizing<String>>,
}

/// 表单初始值聚合，避免构造函数平铺过多参数。
/// 由基础会话推导出的目标字段：名称、地址、代理、外观与连接选项。
pub(crate) struct SessionTargetDefaults {
    pub name: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub identity_choice: Option<transom_core::IdentityId>,
    pub jump_choice: Option<transom_core::SessionId>,
    pub proxy_choice: ProxyChoice,
    pub proxy_host: String,
    pub proxy_port: String,
    pub proxy_username: String,
    pub proxy_password: String,
    pub icon: transom_core::SessionIcon,
    pub color: transom_core::SessionColor,
    pub auto_reconnect: bool,
    pub agent_forward: bool,
    pub wol_mac: String,
    pub mosh_server_path: String,
    pub mosh_server_port: String,
}

pub(crate) struct SessionFormSeed {
    pub base: Option<Session>,
    pub target: SessionTargetDefaults,
    pub connection: ConnectionChoice,
    pub auth: AuthChoice,
    pub save_password: bool,
    pub save_passphrase: bool,
    pub key_path: String,
    pub cert_path: String,
    pub folder_path: String,
    pub startup_commands: String,
    pub connect_timeout: String,
    pub keepalive: String,
    pub serial_port: String,
    pub serial_baud: String,
    pub serial_data_bits: SerialDataBits,
    pub serial_parity: SerialParity,
    pub serial_stop_bits: SerialStopBits,
    pub serial_flow_control: SerialFlowControl,
    pub telnet_encoding: TextEncoding,
    pub ftp_security: FtpSecurity,
    pub ftp_passive: bool,
    pub rdp_domain: String,
    pub rdp_security: RdpSecurity,
    pub rdp_color_depth: RdpColorDepth,
    pub rdp_performance: RdpPerformance,
    pub rdp_dynamic_resolution: bool,
    pub rdp_width: String,
    pub rdp_height: String,
    pub rdp_shared_dir: String,
    pub rdp_audio_mode: RdpAudioMode,
    pub rdp_restricted_admin: bool,
    pub rdp_remote_guard: bool,
    pub rdp_clipboard: bool,
    pub local_working_dir: String,
    pub local_shell: String,
    pub local_shell_args: String,
    pub local_command: String,
    pub local_run_as_admin: bool,
    pub local_env: String,
    pub available_shells: Vec<transom_platform::shell::ShellOption>,
    /// 可选凭据模板清单；表单只认这份快照，不回查目录。
    pub identities: Vec<IdentityOption>,
    /// 会话既有端口转发规则。
    pub forwards: Vec<ForwardRule>,
    /// 可选跳板机清单；同样只认快照。
    pub jump_options: Vec<JumpOption>,
    pub folder_options: Vec<String>,
    /// 全局代理快照。
    pub global_proxy: OutboundProxy,
    /// 语义块模式覆盖。
    pub block_view: BlockViewOverride,
}
