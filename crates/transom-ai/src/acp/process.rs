//! ACP 外部 Agent 子进程的启动、stdio 所有权与退出收割。
//!
//! 设计原理（Why）：外部 CLI 的生命周期必须与一次运行严格绑定。这里集中创建
//! `kill_on_drop` 子进程并持有 stdin/stdout，运行结束后由同一封装显式 kill 和
//! wait，避免调用方遗忘收割或把不同退出路径的进程清理规则写散。

use std::io::ErrorKind;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt as _, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use crate::process_cleanup::terminate_child_and_reap;
use transom_ai_contracts::error::AiError;

use super::{AcpRunInput, configure_acp_process};

/// 一次 ACP 运行持有的子进程与标准输入输出。
const MAX_STDERR_TAIL_BYTES: usize = 4096;

pub(super) struct AcpProcess {
    child: Child,
    pub(super) stdin: ChildStdin,
    pub(super) reader: BufReader<ChildStdout>,
    stderr_tail: Arc<Mutex<String>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

impl AcpProcess {
    /// 按 Agent 配置启动 ACP stdio 子进程并取得通信句柄。
    pub(super) async fn spawn(input: &AcpRunInput) -> Result<Self, AiError> {
        let mut command = Command::new(&input.agent.command);
        command
            .args(&input.agent.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_acp_process(&mut command, &input.agent)?;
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
        let stderr = child.stderr.take().ok_or_else(|| AiError::AcpFailed {
            agent: input.agent.name.clone(),
            reason: "无法获取 ACP 子进程 stderr".to_owned(),
        })?;
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_task = Some(tokio::spawn(drain_stderr(stderr, stderr_tail.clone())));
        Ok(Self {
            child,
            stdin,
            reader: BufReader::new(stdout),
            stderr_tail,
            stderr_task,
        })
    }

    /// 返回子进程 stderr 的有界尾部，用于失败诊断。
    pub(super) fn stderr_tail(&self) -> String {
        self.stderr_tail.lock().clone()
    }

    /// 显式终止并收割子进程；连接断开、取消和正常完成共用同一收尾路径。
    pub(super) async fn shutdown(mut self, agent_name: &str) {
        terminate_child_and_reap(&mut self.child, &format!("ACP Agent {agent_name}")).await;
        if let Some(task) = self.stderr_task.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }
}

impl Drop for AcpProcess {
    fn drop(&mut self) {
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
    }
}

async fn drain_stderr(mut stderr: ChildStderr, tail: Arc<Mutex<String>>) {
    let mut chunk = [0u8; 2048];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let text = String::from_utf8_lossy(&chunk[..read]);
                let mut guard = tail.lock();
                guard.push_str(&text);
                trim_tail(&mut guard, MAX_STDERR_TAIL_BYTES);
            }
        }
    }
}

fn trim_tail(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text.drain(..start);
}
