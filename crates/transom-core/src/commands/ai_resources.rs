//! AI 会话资源范围、面板扩展能力白名单与资源诊断共享契约。
//!
//! 设计原理（Why）：
//! - 会话级资源范围以 `Option<Vec<_>>` 表达“继承全局（None）”或“显式白名单（Some）”，
//!   避免多个互斥布尔标志组合出非法状态；
//! - 面板扩展能力用封闭枚举列出允许的领域能力，未知能力字符串无法通过反序列化进入白名单；
//! - 内置工具目录与能力映射集中定义，工具注册、会话过滤、诊断展示共用同一份事实表。

use serde::{Deserialize, Serialize};

use crate::model::session::HostProtection;

/// AI 面板扩展能力标识（白名单单位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiPanelCapability {
    CoreTools,
    SessionCatalog,
    WorkspaceControl,
    HostMonitor,
    PortForward,
    SftpTransfer,
    ContainerWorkspace,
    GitWorkspace,
    ApiClient,
    Settings,
    MemorySkills,
    RemoteExec,
    RemoteFs,
    TransferFile,
    Subagent,
    Skills,
    McpServers,
}

impl AiPanelCapability {
    /// 全部受支持的内置扩展能力（用于配置界面渲染白名单）。
    pub const ALL: &'static [Self] = &[
        Self::CoreTools,
        Self::SessionCatalog,
        Self::WorkspaceControl,
        Self::HostMonitor,
        Self::PortForward,
        Self::SftpTransfer,
        Self::ContainerWorkspace,
        Self::GitWorkspace,
        Self::ApiClient,
        Self::Settings,
        Self::MemorySkills,
        Self::RemoteExec,
        Self::RemoteFs,
        Self::TransferFile,
        Self::Subagent,
        Self::Skills,
        Self::McpServers,
    ];

    /// 稳定的字符串标识（用于持久化与诊断展示）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CoreTools => "core_tools",
            Self::SessionCatalog => "session_catalog",
            Self::WorkspaceControl => "workspace_control",
            Self::HostMonitor => "host_monitor",
            Self::PortForward => "port_forward",
            Self::SftpTransfer => "sftp_transfer",
            Self::ContainerWorkspace => "container_workspace",
            Self::GitWorkspace => "git_workspace",
            Self::ApiClient => "api_client",
            Self::Settings => "settings",
            Self::MemorySkills => "memory_skills",
            Self::RemoteExec => "remote_exec",
            Self::RemoteFs => "remote_fs",
            Self::TransferFile => "transfer_file",
            Self::Subagent => "subagent",
            Self::Skills => "skills",
            Self::McpServers => "mcp_servers",
        }
    }
}

/// 单个内置工具及其所属扩展能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiToolCatalogEntry {
    pub name: &'static str,
    pub capability: AiPanelCapability,
}

/// 内置工具静态目录（与 `transom-ai` 工具注册表保持同名）。
pub const BUILTIN_TOOL_CATALOG: &[AiToolCatalogEntry] = &[
    AiToolCatalogEntry {
        name: "read_tool_output",
        capability: AiPanelCapability::CoreTools,
    },
    AiToolCatalogEntry {
        name: "update_plan",
        capability: AiPanelCapability::CoreTools,
    },
    AiToolCatalogEntry {
        name: "request_user_input",
        capability: AiPanelCapability::CoreTools,
    },
    AiToolCatalogEntry {
        name: "search_knowledge",
        capability: AiPanelCapability::MemorySkills,
    },
    AiToolCatalogEntry {
        name: "delegate_task",
        capability: AiPanelCapability::Subagent,
    },
    AiToolCatalogEntry {
        name: "load_skill",
        capability: AiPanelCapability::Skills,
    },
    AiToolCatalogEntry {
        name: "session_catalog",
        capability: AiPanelCapability::SessionCatalog,
    },
    AiToolCatalogEntry {
        name: "workspace_control",
        capability: AiPanelCapability::WorkspaceControl,
    },
    AiToolCatalogEntry {
        name: "sftp_transfer",
        capability: AiPanelCapability::SftpTransfer,
    },
    AiToolCatalogEntry {
        name: "host_monitor",
        capability: AiPanelCapability::HostMonitor,
    },
    AiToolCatalogEntry {
        name: "port_forward_ops",
        capability: AiPanelCapability::PortForward,
    },
    AiToolCatalogEntry {
        name: "container_workspace",
        capability: AiPanelCapability::ContainerWorkspace,
    },
    AiToolCatalogEntry {
        name: "git_workspace",
        capability: AiPanelCapability::GitWorkspace,
    },
    AiToolCatalogEntry {
        name: "api_client",
        capability: AiPanelCapability::ApiClient,
    },
    AiToolCatalogEntry {
        name: "app_settings_ops",
        capability: AiPanelCapability::Settings,
    },
    AiToolCatalogEntry {
        name: "ai_memory_skills",
        capability: AiPanelCapability::MemorySkills,
    },
    AiToolCatalogEntry {
        name: "remote_exec",
        capability: AiPanelCapability::RemoteExec,
    },
    AiToolCatalogEntry {
        name: "remote_exec_bulk",
        capability: AiPanelCapability::RemoteExec,
    },
    AiToolCatalogEntry {
        name: "remote_fs",
        capability: AiPanelCapability::RemoteFs,
    },
    AiToolCatalogEntry {
        name: "transfer_file",
        capability: AiPanelCapability::TransferFile,
    },
    AiToolCatalogEntry {
        name: "inspect_host_runtime",
        capability: AiPanelCapability::HostMonitor,
    },
    AiToolCatalogEntry {
        name: "container_ops",
        capability: AiPanelCapability::ContainerWorkspace,
    },
    AiToolCatalogEntry {
        name: "get_recent_blocks",
        capability: AiPanelCapability::WorkspaceControl,
    },
    AiToolCatalogEntry {
        name: "read_terminal",
        capability: AiPanelCapability::WorkspaceControl,
    },
    AiToolCatalogEntry {
        name: "propose_host_memory",
        capability: AiPanelCapability::MemorySkills,
    },
    AiToolCatalogEntry {
        name: "port_forward",
        capability: AiPanelCapability::PortForward,
    },
    AiToolCatalogEntry {
        name: "compare_hosts",
        capability: AiPanelCapability::HostMonitor,
    },
];

/// 会话级资源允许范围；`None` 表示继承全局配置，`Some` 表示显式白名单（允许为空）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConversationResourceScope {
    #[serde(default)]
    pub allowed_skills: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_mcp_servers: Option<Vec<String>>,
    #[serde(default)]
    pub allowed_capabilities: Option<Vec<AiPanelCapability>>,
}

impl AiConversationResourceScope {
    /// 规范化白名单（去空白、去重、排序能力枚举），保持 `Some(empty)` 的“全部禁用”语义。
    pub fn normalized(&self) -> Self {
        fn normalize_ids(list: &Option<Vec<String>>) -> Option<Vec<String>> {
            list.as_ref().map(|items| {
                let mut out = Vec::with_capacity(items.len());
                let mut seen = Vec::with_capacity(items.len());
                for item in items {
                    let trimmed = item.trim();
                    let key = trimmed.trim_start_matches('/').to_ascii_lowercase();
                    if !trimmed.is_empty() && !seen.iter().any(|existing| existing == &key) {
                        seen.push(key);
                        out.push(trimmed.to_owned());
                    }
                }
                out
            })
        }
        let allowed_capabilities = self.allowed_capabilities.as_ref().map(|caps| {
            let mut out: Vec<AiPanelCapability> = Vec::with_capacity(caps.len());
            for cap in AiPanelCapability::ALL {
                if caps.contains(cap) {
                    out.push(*cap);
                }
            }
            out
        });
        Self {
            allowed_skills: normalize_ids(&self.allowed_skills),
            allowed_tools: normalize_ids(&self.allowed_tools),
            allowed_mcp_servers: normalize_ids(&self.allowed_mcp_servers),
            allowed_capabilities,
        }
    }

    /// 技能是否允许（同时匹配技能 ID 与去掉前导斜杠的命令名，大小写无关）。
    pub fn allows_skill(&self, id: &str, command: &str) -> bool {
        let Some(list) = &self.allowed_skills else {
            return true;
        };
        let id = id.trim().trim_start_matches('/').to_ascii_lowercase();
        let cmd = command.trim().trim_start_matches('/').to_ascii_lowercase();
        list.iter().any(|item| {
            let item = item.trim().trim_start_matches('/').to_ascii_lowercase();
            item == id || item == cmd
        })
    }

    /// 工具名是否允许。
    pub fn allows_tool(&self, name: &str) -> bool {
        self.allowed_tools
            .as_ref()
            .is_none_or(|list| list.iter().any(|item| item.trim() == name))
    }

    /// MCP Server 是否允许（`"transom"` 表示内置反向 MCP 服务）。
    pub fn allows_mcp(&self, server_id: &str) -> bool {
        self.allowed_mcp_servers
            .as_ref()
            .is_none_or(|list| list.iter().any(|item| item.trim() == server_id))
    }

    /// 扩展能力是否在白名单内。
    pub fn allows_capability(&self, capability: AiPanelCapability) -> bool {
        self.allowed_capabilities
            .as_ref()
            .is_none_or(|list| list.contains(&capability))
    }
}

/// 外部 MCP Server 配置（用于 ACP 会话按白名单下发）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiMcpServerConfig {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

impl AiMcpServerConfig {
    /// 规范化配置并校验必填字段。
    ///
    /// # Errors
    /// 标识或命令为空时返回中文错误。
    pub fn normalized(&self) -> Result<Self, String> {
        let id = self.id.trim();
        let command = self.command.trim();
        if id.is_empty() {
            return Err("MCP Server 标识不能为空".to_owned());
        }
        if command.is_empty() {
            return Err("MCP Server 启动命令不能为空".to_owned());
        }
        let name = if self.name.trim().is_empty() {
            id.to_owned()
        } else {
            self.name.trim().to_owned()
        };
        Ok(Self {
            id: id.to_owned(),
            name,
            command: command.to_owned(),
            args: self
                .args
                .iter()
                .map(|arg| arg.trim().to_owned())
                .filter(|arg| !arg.is_empty())
                .collect(),
            enabled: self.enabled,
        })
    }
}

/// 资源类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiResourceKind {
    Skill,
    Tool,
    McpServer,
    AcpAgent,
}

/// 统一资源诊断条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiResourceDiagnostic {
    pub kind: AiResourceKind,
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub available: bool,
    pub allowed_in_session: bool,
    pub detail: String,
    pub install_command: Option<String>,
}

/// 可见的审批授权缓存条目。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiApprovalGrantDto {
    pub namespace: String,
    pub host_id: Option<String>,
    pub protection: HostProtection,
    pub prefix: String,
}

#[cfg(test)]
mod tests {
    use super::{AiConversationResourceScope, AiMcpServerConfig, AiPanelCapability};

    #[test]
    fn scope_none_inherits_and_some_empty_denies_all() {
        let inherit = AiConversationResourceScope::default();
        assert!(inherit.allows_skill("ops", "/ops"));
        assert!(inherit.allows_tool("remote_exec"));
        assert!(inherit.allows_capability(AiPanelCapability::RemoteExec));
        let deny = AiConversationResourceScope {
            allowed_skills: Some(Vec::new()),
            allowed_tools: Some(Vec::new()),
            allowed_mcp_servers: Some(Vec::new()),
            allowed_capabilities: Some(Vec::new()),
        };
        assert!(!deny.allows_skill("ops", "/ops"));
        assert!(!deny.allows_tool("remote_exec"));
        assert!(!deny.allows_mcp("transom"));
        assert!(!deny.allows_capability(AiPanelCapability::CoreTools));
    }

    #[test]
    fn scope_normalizes_and_filters_whitelists() {
        let scope = AiConversationResourceScope {
            allowed_skills: Some(vec![" /OPS ".to_owned(), "ops".to_owned()]),
            allowed_tools: Some(vec!["remote_exec".to_owned()]),
            allowed_mcp_servers: Some(vec!["transom".to_owned()]),
            allowed_capabilities: Some(vec![
                AiPanelCapability::RemoteExec,
                AiPanelCapability::RemoteExec,
            ]),
        }
        .normalized();
        assert_eq!(scope.allowed_skills, Some(vec!["/OPS".to_owned()]));
        assert!(scope.allows_skill("ops", "/ops"));
        assert!(!scope.allows_tool("remote_fs"));
        assert!(scope.allows_mcp("transom"));
        assert!(scope.allows_capability(AiPanelCapability::RemoteExec));
        assert!(!scope.allows_capability(AiPanelCapability::RemoteFs));
    }

    #[test]
    fn mcp_config_requires_id_and_command() {
        let config = AiMcpServerConfig {
            id: " mcp-fs ".to_owned(),
            name: String::new(),
            command: " npx ".to_owned(),
            args: vec![" -y ".to_owned(), "-s".to_owned()],
            enabled: true,
        };
        let normalized = config.normalized().expect("配置应合法");
        assert_eq!(normalized.id, "mcp-fs");
        assert_eq!(normalized.name, "mcp-fs");
        assert_eq!(normalized.args, vec!["-y", "-s"]);
        assert!(AiMcpServerConfig::default().normalized().is_err());
    }
}
