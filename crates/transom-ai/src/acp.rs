//! ACP（Agent Client Protocol）外部编程 Agent（Claude Code / Codex / Kimi CLI）stdio 客户端。
//!
//! 设计原理（Why）：
//! - 通过标准 ACP JSON-RPC 2.0 over stdio 在侧边栏原生驱动外部编程 Agent，同时可把 Transom
//!   自身的 `--mcp-stdio` 服务作为 MCP Server 声明给外部 Agent，使其复用已连接的 SSH 会话；
//! - 子进程统一配置 `kill_on_drop(true)`，并在取消、完成或异常退出时显式执行 `kill` + `wait`
//!   收割进程控制块，杜绝僵尸进程与脱缰孤儿进程。

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runner::AgentEvent;
use crate::stage::try_emit_stage;
use transom_ai_contracts::acp::{
    CLAUDE_CODE_ACP_AGENT_ID, augmented_path_env, resolve_claude_code_executable,
};
pub use transom_ai_contracts::acp::{acp_tools_bin_dir, is_acp_command_available};
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::config::AcpAgentConfig;
use transom_ai_contracts::error::AiError;
use transom_ai_contracts::exec_policy::ExecPolicyRule;
use transom_ai_contracts::policy::{ExecutionMode, HostProtection};
use transom_core::AiRunStage;

mod capabilities;
mod process;
mod protocol;
mod session;

/// 恢复既有 ACP 外部会话所需的元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSessionResume {
    /// 上次会话建立时由 Agent 分配的外部会话 ID。
    pub external_session_id: String,
    /// 上次会话使用的固定工作目录。
    pub cwd: String,
}

/// 本次 ACP 会话初始化或恢复后得到的实际会话信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSessionInfo {
    pub external_session_id: String,
    pub cwd: String,
    /// 是否通过 `session/load` 或 `session/resume` 恢复了既有会话。
    pub resumed: bool,
    /// initialize 协商得到的 Agent 能力。
    pub capabilities: transom_ai_contracts::acp::AcpCapabilities,
    /// 会话响应声明的动态配置项。
    pub config_options: Vec<transom_ai_contracts::acp::AcpConfigOption>,
}

/// 启动一次 ACP 外部 Agent 对话的输入参数。
pub struct AcpRunInput {
    pub agent: AcpAgentConfig,
    pub prompt: String,
    pub model: Option<String>,
    /// ACP 动态推理等级选项值（对应 configOptions 的 thought_level）。
    pub effort: Option<String>,
    /// 结构化图片附件：`(media_type, base64)`。
    pub images_base64: Vec<(String, String)>,
    pub cwd: Option<String>,
    /// 既有外部会话信息；存在且 Agent 支持恢复时复用同一外部会话。
    pub resume: Option<AcpSessionResume>,
    /// 会话建立后写入实际外部会话 ID 与目录，供控制平面回写对话绑定。
    pub session_capture: Option<Arc<Mutex<Option<AcpSessionInfo>>>>,
    pub mcp_stdio_exe: Option<String>,
    /// 按会话白名单筛选后的外部 MCP Server 配置。
    pub extra_mcp_servers: Vec<transom_ai_contracts::AiMcpServerConfig>,
    pub events: mpsc::Sender<AgentEvent>,
    pub execution_mode: Arc<parking_lot::RwLock<ExecutionMode>>,
    pub protection: HostProtection,
    pub plan_mode: bool,
    pub exec_policy_rules: Vec<ExecPolicyRule>,
    pub approval_scope: ApprovalScope,
    pub approval_grants: Arc<parking_lot::RwLock<ApprovalGrantStore>>,
    pub cancel: CancellationToken,
}

/// 为 ACP 子进程配置 PATH 与本地 Agent 运行时。
///
/// Claude Code ACP 必须复用本地 `claude`，禁止静默回退到适配器内置版本。
/// 该配置同时用于正常运行与模型探测，确保两条链路看到的 Agent 版本一致。
pub(crate) fn configure_acp_process(
    command: &mut Command,
    agent: &AcpAgentConfig,
) -> Result<(), AiError> {
    if let Some(path_env) = augmented_path_env() {
        command.env("PATH", path_env);
    }
    if agent.id != CLAUDE_CODE_ACP_AGENT_ID {
        return Ok(());
    }

    let path = resolve_claude_code_executable().map_err(|reason| AiError::AcpFailed {
        agent: agent.name.clone(),
        reason: format!(
            "{reason}。请先安装 Claude Code，或通过 CLAUDE_CODE_EXECUTABLE 配置绝对路径"
        ),
    })?;
    command.env("CLAUDE_CODE_EXECUTABLE", &path);
    log::info!(
        "ACP Agent（{}）使用本地 Claude Code: {}",
        agent.name,
        path.display()
    );
    Ok(())
}

/// 通过 ACP stdio 协议执行单轮外部 Coding Agent 对话并流式回传事件。
///
/// # Errors
/// 进程启动失败、握手超时、JSON-RPC 错误或用户取消时返回 [`AiError`]。
pub async fn run_acp_turn(input: AcpRunInput) -> Result<(), AiError> {
    if input.agent.command.trim().is_empty() {
        return Err(AiError::ConfigNotReady {
            field: "acp_agent.command",
        });
    }

    try_emit_stage(&input.events, AiRunStage::StartingAcpAgent);
    let mut process = process::AcpProcess::spawn(&input).await?;
    let result =
        protocol::drive_acp_protocol(&input, &mut process.stdin, &mut process.reader).await;
    process.shutdown(&input.agent.name).await;
    result
}

#[cfg(test)]
mod tests {
    use super::is_acp_command_available;

    #[test]
    fn checks_acp_command_availability() {
        assert!(!is_acp_command_available(""));
        assert!(!is_acp_command_available("   "));
        assert!(!is_acp_command_available(
            "definitely-nonexistent-acp-bin-xyz"
        ));
        #[cfg(unix)]
        {
            assert!(is_acp_command_available("sh"));
            assert!(is_acp_command_available("/bin/sh"));
        }
        #[cfg(windows)]
        {
            assert!(is_acp_command_available("cmd"));
            assert!(is_acp_command_available("cmd.exe"));
        }
    }
}
