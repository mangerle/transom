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
    AcpConfigOption, CLAUDE_CODE_ACP_AGENT_ID, augmented_path_env, resolve_claude_code_executable,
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

/// 可跨轮复用的 ACP 外部 Agent 连接：持有已初始化的子进程、会话信息与请求序号状态。
pub struct AcpConnection {
    process: Option<process::AcpProcess>,
    session: Option<AcpSessionInfo>,
    config_options: Vec<AcpConfigOption>,
    id_seq: session::RpcIdSeq,
    agent_fingerprint: String,
}

impl Default for AcpConnection {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpConnection {
    /// 创建尚未启动子进程的空连接。
    pub fn new() -> Self {
        Self {
            process: None,
            session: None,
            config_options: Vec::new(),
            id_seq: session::RpcIdSeq::new(),
            agent_fingerprint: String::new(),
        }
    }

    /// 在复用或新建的 ACP 会话上执行一轮对话；成功时保留进程供下一轮复用。
    ///
    /// # Errors
    /// 进程启动失败、握手超时、JSON-RPC 错误或用户取消时返回 [`AiError`]，
    /// 并关闭当前连接以便下一轮重建。
    pub async fn run_turn(&mut self, input: &AcpRunInput) -> Result<(), AiError> {
        let result = self.run_turn_inner(input).await;
        if let Err(error) = result {
            let stderr_tail = self
                .process
                .as_ref()
                .map(process::AcpProcess::stderr_tail)
                .unwrap_or_default();
            let agent_name = input.agent.name.clone();
            self.close(&agent_name).await;
            return Err(attach_stderr_tail(error, stderr_tail));
        }
        Ok(())
    }

    async fn run_turn_inner(&mut self, input: &AcpRunInput) -> Result<(), AiError> {
        if input.agent.command.trim().is_empty() {
            return Err(AiError::ConfigNotReady {
                field: "acp_agent.command",
            });
        }
        let fingerprint = agent_fingerprint(&input.agent);
        let resume_mismatch = input.resume.as_ref().is_some_and(|resume| {
            !resume.external_session_id.trim().is_empty()
                && self.session.as_ref().is_some_and(|session| {
                    session.external_session_id != resume.external_session_id
                })
        });
        let needs_new_process = self.process.is_none()
            || self.session.is_none()
            || self.agent_fingerprint != fingerprint
            || resume_mismatch;
        if needs_new_process {
            let agent_name = input.agent.name.clone();
            self.close(&agent_name).await;
            let resuming = input
                .resume
                .as_ref()
                .is_some_and(|resume| !resume.external_session_id.trim().is_empty());
            if resuming {
                try_emit_stage(&input.events, AiRunStage::RestoringAcpSession);
            } else {
                try_emit_stage(&input.events, AiRunStage::StartingAcpAgent);
            }
            let mut process = process::AcpProcess::spawn(input).await?;
            self.id_seq = session::RpcIdSeq::new();
            let session = match session::initialize_acp_session(
                input,
                &mut process.stdin,
                &mut process.reader,
                &mut self.id_seq,
            )
            .await
            {
                Ok(session) => session,
                Err(error) => {
                    let stderr_tail = process.stderr_tail();
                    process.shutdown(&input.agent.name).await;
                    return Err(attach_stderr_tail(error, stderr_tail));
                }
            };
            self.config_options = session.config_options.clone();
            self.agent_fingerprint = fingerprint;
            self.session = Some(session);
            self.process = Some(process);
        } else {
            let session_id = self
                .session
                .as_ref()
                .map(|session| session.external_session_id.clone())
                .ok_or_else(|| AiError::AcpFailed {
                    agent: input.agent.name.clone(),
                    reason: "ACP 会话状态缺失".to_owned(),
                })?;
            let config_options = self.config_options.clone();
            let Some(process) = self.process.as_mut() else {
                return Err(AiError::AcpFailed {
                    agent: input.agent.name.clone(),
                    reason: "ACP 子进程不可用".to_owned(),
                });
            };
            capabilities::apply_session_config(
                input,
                &mut process.stdin,
                &mut process.reader,
                &mut self.id_seq,
                &session_id,
                &config_options,
            )
            .await?;
        }

        let session = self.session.clone().ok_or_else(|| AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "ACP 会话初始化未完成".to_owned(),
        })?;
        if let Some(capture) = &input.session_capture {
            *capture.lock() = Some(session.clone());
        }
        input
            .events
            .send(AgentEvent::AcpSessionEstablished(session.clone()))
            .await
            .map_err(|_| AiError::AcpFailed {
                agent: input.agent.name.clone(),
                reason: "ACP 事件接收端已关闭，运行已终止".to_owned(),
            })?;
        let Some(process) = self.process.as_mut() else {
            return Err(AiError::AcpFailed {
                agent: input.agent.name.clone(),
                reason: "ACP 子进程不可用".to_owned(),
            });
        };
        protocol::drive_prompt_turn(
            input,
            &mut process.stdin,
            &mut process.reader,
            &mut self.id_seq,
            &session,
        )
        .await
    }

    /// 显式关闭子进程并重置连接状态；重复调用安全。
    pub async fn shutdown(&mut self, agent_name: &str) {
        self.close(agent_name).await;
    }

    async fn close(&mut self, agent_name: &str) {
        self.session = None;
        self.config_options.clear();
        self.agent_fingerprint.clear();
        self.id_seq = session::RpcIdSeq::new();
        if let Some(process) = self.process.take() {
            process.shutdown(agent_name).await;
        }
    }
}

fn agent_fingerprint(agent: &AcpAgentConfig) -> String {
    format!(
        "{}|{}|{}",
        agent.id,
        agent.command,
        agent.args.join("\u{1f}")
    )
}

fn attach_stderr_tail(error: AiError, stderr_tail: String) -> AiError {
    match error {
        AiError::AcpFailed { agent, reason } if !stderr_tail.trim().is_empty() => {
            AiError::AcpFailed {
                agent,
                reason: format!("{reason}\n子进程 stderr 尾部:\n{stderr_tail}"),
            }
        }
        other => other,
    }
}

/// 通过 ACP stdio 协议执行单轮外部 Coding Agent 对话并流式回传事件。
///
/// # Errors
/// 进程启动失败、握手超时、JSON-RPC 错误或用户取消时返回 [`AiError`]。
pub async fn run_acp_turn(input: AcpRunInput) -> Result<(), AiError> {
    let mut connection = AcpConnection::new();
    let result = connection.run_turn(&input).await;
    connection.shutdown(&input.agent.name).await;
    result
}

/// 在控制平面持有的可复用连接上执行单轮 ACP 对话。
///
/// # Errors
/// 与 [`run_acp_turn`] 相同；失败时连接会被关闭，下一轮自动重建。
pub async fn run_acp_turn_on_connection(
    input: AcpRunInput,
    connection: &mut AcpConnection,
) -> Result<(), AiError> {
    connection.run_turn(&input).await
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
