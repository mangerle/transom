//! ACP（Agent Client Protocol）外部编程 Agent（Claude Code / Codex / Kimi CLI）stdio 客户端。
//!
//! 设计原理（Why）：
//! - 通过标准 ACP JSON-RPC 2.0 over stdio 在侧边栏原生驱动外部编程 Agent，同时可把 Transom
//!   自身的 `--mcp-stdio` 服务作为 MCP Server 声明给外部 Agent，使其复用已连接的 SSH 会话；
//! - 子进程统一配置 `kill_on_drop(true)`，并在取消、完成或异常退出时显式执行 `kill` + `wait`
//!   收割进程控制块，杜绝僵尸进程与脱缰孤儿进程。

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runner::AgentEvent;
pub use transom_ai_contracts::acp::{acp_tools_bin_dir, is_acp_command_available};
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::config::AcpAgentConfig;
use transom_ai_contracts::error::AiError;
use transom_ai_contracts::exec_policy::ExecPolicyRule;
use transom_ai_contracts::policy::{ExecutionMode, HostProtection};

mod process;
mod protocol;
mod session;

/// 启动一次 ACP 外部 Agent 对话的输入参数。
pub struct AcpRunInput {
    pub agent: AcpAgentConfig,
    pub prompt: String,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub mcp_stdio_exe: Option<String>,
    pub events: mpsc::Sender<AgentEvent>,
    pub execution_mode: Arc<parking_lot::RwLock<ExecutionMode>>,
    pub protection: HostProtection,
    pub plan_mode: bool,
    pub exec_policy_rules: Vec<ExecPolicyRule>,
    pub approval_scope: ApprovalScope,
    pub approval_grants: Arc<parking_lot::RwLock<ApprovalGrantStore>>,
    pub cancel: CancellationToken,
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
