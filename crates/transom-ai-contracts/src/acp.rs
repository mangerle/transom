//! ACP 命令发现与用户级工具目录解析。
//!
//! 设计原理（Why）：界面需要展示外部 Agent 是否已安装，而该判断只依赖环境
//! 变量与文件元数据，不应迫使 UI 链接进程启动、网络客户端或模型运行时。

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use transom_core::{AcpCapabilities, AcpConfigOption, AcpSelectOption};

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

/// 解析 ACP `initialize` 响应中的能力声明。
pub fn parse_acp_capabilities(initialize_response: &Value) -> AcpCapabilities {
    let root = initialize_response
        .get("result")
        .unwrap_or(initialize_response);
    let caps = root.get("agentCapabilities").unwrap_or(root);
    AcpCapabilities {
        load_session: caps
            .get("loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        resume_session: caps.pointer("/sessionCapabilities/resume").is_some(),
        image_input: caps
            .pointer("/promptCapabilities/image")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || caps
                .get("imageInput")
                .and_then(Value::as_bool)
                .unwrap_or(false),
    }
}

/// 解析 ACP `session/new`、`session/load` 或 `session/resume` 响应中的动态配置项。
pub fn parse_acp_config_options(payload: &Value) -> Vec<AcpConfigOption> {
    let root = payload.get("result").unwrap_or(payload);
    let Some(opts) = root.get("configOptions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(opts.len());
    for opt in opts {
        let category_raw = opt
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let id = opt
            .get("id")
            .or_else(|| opt.get("configId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| (!category_raw.is_empty()).then(|| category_raw.clone()));
        let Some(id) = id else {
            continue;
        };
        let category = category_raw;
        let name = opt
            .get("name")
            .or_else(|| opt.get("label"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| id.clone());
        let current_value = opt
            .get("currentValue")
            .or_else(|| opt.get("current_value"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut options = Vec::new();
        if let Some(choices) = opt.get("options").and_then(Value::as_array) {
            options.reserve(choices.len());
            for choice in choices {
                let Some(value) = choice
                    .get("value")
                    .or_else(|| choice.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                if options
                    .iter()
                    .any(|existing: &AcpSelectOption| existing.value == value)
                {
                    continue;
                }
                let label = choice
                    .get("name")
                    .or_else(|| choice.get("label"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_owned());
                options.push(AcpSelectOption {
                    value: value.to_owned(),
                    label,
                });
            }
        }
        out.push(AcpConfigOption {
            id,
            category,
            name,
            current_value,
            options,
        });
    }
    out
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
    use super::is_acp_command_available;

    #[test]
    fn empty_command_is_unavailable() {
        assert!(!is_acp_command_available(""));
        assert!(!is_acp_command_available("   "));
    }

    #[cfg(unix)]
    #[test]
    fn resolves_absolute_executable() {
        use std::path::PathBuf;

        use super::resolve_acp_command;

        assert_eq!(
            resolve_acp_command("/bin/sh"),
            Some(PathBuf::from("/bin/sh"))
        );
    }

    #[test]
    fn parses_capabilities_and_dynamic_config_options() {
        let init = serde_json::json!({
            "result": {
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": { "resume": {} },
                    "promptCapabilities": { "image": true }
                }
            }
        });
        let caps = super::parse_acp_capabilities(&init);
        assert!(caps.load_session && caps.resume_session && caps.image_input);

        let session = serde_json::json!({
            "result": {
                "configOptions": [{
                    "id": "reasoning",
                    "category": "thought_level",
                    "name": "推理等级",
                    "currentValue": "high",
                    "options": [
                        {"value": "low", "name": "低"},
                        {"value": "high", "name": "高"}
                    ]
                }]
            }
        });
        let options = super::parse_acp_config_options(&session);
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].id, "reasoning");
        assert!(options[0].accepts_value("high"));
        assert!(!options[0].accepts_value("medium"));
        assert_eq!(options[0].current_label().as_deref(), Some("高"));
    }
}
