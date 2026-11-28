//! ACP 外部 Agent 子进程的启动、stdio 所有权与退出收割。
//!
//! 设计原理（Why）：外部 CLI 的生命周期必须与一次运行严格绑定。这里集中创建
//! `kill_on_drop` 子进程并持有 stdin/stdout，运行结束后由同一封装显式 kill 和
//! wait，避免调用方遗忘收割或把不同退出路径的进程清理规则写散。

use std::io::ErrorKind;
use std::process::Stdio;

use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::process_cleanup::terminate_child_and_reap;
use transom_ai_contracts::acp::augmented_path_env;
use transom_ai_contracts::error::AiError;

use super::AcpRunInput;

/// 一次 ACP 运行持有的子进程与标准输入输出。
pub(super) struct AcpProcess {
    child: Child,
    pub(super) stdin: ChildStdin,
    pub(super) reader: BufReader<ChildStdout>,
}

impl AcpProcess {
    /// 按 Agent 配置启动 ACP stdio 子进程并取得通信句柄。
    pub(super) async fn spawn(input: &AcpRunInput) -> Result<Self, AiError> {
        let mut command = Command::new(&input.agent.command);
        command
            .args(&input.agent.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(path_env) = augmented_path_env() {
            command.env("PATH", path_env);
        }
        if let Some(dir) = &input.cwd
            && !dir.trim().is_empty()
        {
            command.current_dir(dir);
        }

        let mut child = command.spawn().map_err(|err| {
            let reason = if err.kind() == ErrorKind::NotFound {
                format!(
                    "未在系统 PATH 中找到可执行文件 `{}`。请先安装对应 CLI 工具并在设置中确认命令路径，或切换回“内置 AI”模式",
                    input.agent.command
                )
            } else {
                format!("启动外部 ACP Agent（{}）失败: {err}", input.agent.command)
            };
            AiError::AcpFailed {
                agent: input.agent.name.clone(),
                reason,
            }
        })?;
        let stdin = child.stdin.take().ok_or_else(|| AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "无法获取 ACP 子进程 stdin".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "无法获取 ACP 子进程 stdout".to_owned(),
        })?;
        Ok(Self {
            child,
            stdin,
            reader: BufReader::new(stdout),
        })
    }

    /// 显式终止并收割子进程；连接断开、取消和正常完成共用同一收尾路径。
    pub(super) async fn shutdown(mut self, agent_name: &str) {
        terminate_child_and_reap(&mut self.child, &format!("ACP Agent {agent_name}")).await;
    }
}
