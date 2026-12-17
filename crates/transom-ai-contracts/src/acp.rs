//! ACP 命令发现与用户级工具目录解析。
//!
//! 设计原理（Why）：界面需要展示外部 Agent 是否已安装，而该判断只依赖环境
//! 变量与文件元数据，不应迫使 UI 链接进程启动、网络客户端或模型运行时。

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config_presets::AcpAgentConfig;

/// 本地对话与外部 ACP Agent 会话的持久绑定。
///
/// 设计原理（Why）：外部 ACP 会话的上下文存在 Agent 进程或其远端会话中，
/// 本地必须保存恢复所需的稳定标识，才能让同一对话的后续轮次继续同一外部会话。
/// 这里只保存非敏感元数据，不保存任何凭据或完整历史正文。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSessionBinding {
    /// 绑定的 ACP Agent 配置 ID。
    #[serde(default)]
    pub agent_id: String,
    /// Agent 侧 `session/new` 返回的外部会话 ID。
    #[serde(default)]
    pub external_session_id: String,
    /// 会话建立时固定下来的工作目录，恢复会话时沿用。
    #[serde(default)]
    pub cwd: String,
    /// 会话当前使用的模型 ID；为空表示沿用 Agent 默认值。
    #[serde(default)]
    pub model_id: String,
}

/// Claude Code ACP 预设的稳定标识。
pub const CLAUDE_CODE_ACP_AGENT_ID: &str = "claude-code";

/// 返回用户级免 root 安装的 ACP 工具 bin 目录（`$HOME/.transom/acp-tools/bin`）。
pub fn acp_tools_bin_dir() -> Option<PathBuf> {
    let home = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
    let base = PathBuf::from(home).join(".transom").join("acp-tools");
    Some(if cfg!(windows) {
        base
    } else {
        base.join("bin")
    })
}

fn augmented_path_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(bin) = acp_tools_bin_dir() {
        dirs.push(bin);
    }
    if let Some(home) = env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local").join("bin"));
    }
    if let Some(path_var) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path_var));
    }
    dirs
}

/// 返回加入 Transom ACP 工具目录后的完整 `PATH`。
pub fn augmented_path_env() -> Option<OsString> {
    env::join_paths(augmented_path_dirs()).ok()
}

#[cfg(windows)]
fn executable_path(candidate: &Path) -> Option<PathBuf> {
    if candidate.is_file() {
        return Some(candidate.to_path_buf());
    }
    if candidate.extension().is_some() {
        return None;
    }
    ["exe", "cmd", "bat", "com"]
        .into_iter()
        .map(|ext| candidate.with_extension(ext))
        .find(|path| path.is_file())
}

#[cfg(not(windows))]
fn executable_path(candidate: &Path) -> Option<PathBuf> {
    candidate.is_file().then(|| candidate.to_path_buf())
}

/// 将命令名或路径解析为可直接启动的路径。
///
/// 设计原理（Why）：ACP 适配器可能要求显式传入底层 Agent 可执行文件的绝对路径；
/// 这里复用与“是否已安装”完全相同的 PATH 搜索规则，避免 UI 判定可用而运行时找不到。
pub fn resolve_acp_command(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains(std::path::MAIN_SEPARATOR) || trimmed.contains('/') {
        return executable_path(Path::new(trimmed));
    }
    augmented_path_dirs()
        .into_iter()
        .find_map(|dir| executable_path(&dir.join(trimmed)))
}

/// 检测外部 ACP Agent 可执行命令是否在当前 `PATH`（或用户级 `.transom/acp-tools/bin`）中可用。
pub fn is_acp_command_available(command: &str) -> bool {
    resolve_acp_command(command).is_some()
}

/// 解析 Claude Code ACP 必须复用的本地 Claude Code 可执行文件。
///
/// 显式的 `CLAUDE_CODE_EXECUTABLE` 优先级最高；未设置时才从增强后的 PATH
/// 查找 `claude`。显式值必须是绝对路径，避免适配器的 JavaScript 运行时以错误
/// 工作目录解析相对路径。
///
/// # Errors
/// 显式路径不是绝对路径、文件不存在，或本机未安装 `claude` 时返回中文原因。
pub fn resolve_claude_code_executable() -> Result<PathBuf, String> {
    if let Some(raw) = env::var_os("CLAUDE_CODE_EXECUTABLE") {
        let path = PathBuf::from(raw);
        if !path.is_absolute() {
            return Err(format!(
                "CLAUDE_CODE_EXECUTABLE 必须指向本地 Claude Code 的绝对路径，当前值: {}",
                path.display()
            ));
        }
        return is_acp_command_available(&path.to_string_lossy())
            .then_some(path)
            .ok_or_else(|| {
                "CLAUDE_CODE_EXECUTABLE 指向的本地 Claude Code 不存在或不是文件".to_owned()
            });
    }

    let path = resolve_acp_command("claude")
        .ok_or_else(|| "未找到本地 Claude Code 可执行文件 `claude`".to_owned())?;
    if path.is_absolute() {
        Ok(path)
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|err| format!("无法解析本地 Claude Code 绝对路径: {err}"))
    }
}

/// 判断 ACP Agent 是否同时具备适配器命令和必需的本地 Agent 运行时。
///
/// Claude Code ACP 不允许静默回退到适配器内置版本，因此本地 `claude` 缺失时
/// 即使 `claude-code-acp` 已安装，也应显示为不可用并阻止启动。
pub fn is_acp_agent_available(agent: &AcpAgentConfig) -> bool {
    if !is_acp_command_available(&agent.command) {
        return false;
    }
    agent.id != CLAUDE_CODE_ACP_AGENT_ID || resolve_claude_code_executable().is_ok()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{is_acp_command_available, resolve_acp_command};

    #[test]
    fn empty_command_is_unavailable() {
        assert!(!is_acp_command_available(""));
        assert!(!is_acp_command_available("   "));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_absolute_executable() {
        assert_eq!(
            resolve_acp_command("/bin/sh"),
            Some(PathBuf::from("/bin/sh"))
        );
    }
}
