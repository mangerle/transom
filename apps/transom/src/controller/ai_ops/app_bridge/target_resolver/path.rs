//! AI 工具目标路径的 SFTP 打开、只读保护、目录创建与 Shell 引号处理。

use transom_ai::{HostProtection, ToolError};
use transom_net::{SftpClient, SshRemote};

use crate::controller::ai_ops::mcp_bridge::McpLiveSession;

/// 确保目标会话拥有可用 SFTP 客户端（未开启时按需通过现有 SSH 连接打开）。
pub(in crate::controller::ai_ops::app_bridge) async fn ensure_sftp(
    session: &McpLiveSession,
) -> Result<SftpClient, ToolError> {
    if let Some(sftp) = &session.sftp {
        return Ok(sftp.clone());
    }
    SftpClient::open(&session.remote)
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: format!("打开远端 SFTP 通道失败: {error}"),
        })
}

/// 只读主机保护兜底拦截。
pub(in crate::controller::ai_ops::app_bridge) fn guard_readonly(
    session: &McpLiveSession,
    is_write: bool,
) -> Result<(), ToolError> {
    if is_write && session.meta.protection == HostProtection::ReadOnly {
        return Err(ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: format!(
                "主机「{}」当前为只读保护模式（ReadOnly），已拦截写入或变更操作",
                session.meta.host_name
            ),
        });
    }
    Ok(())
}

pub(in crate::controller::ai_ops::app_bridge) async fn ensure_remote_dir(
    remote: &SshRemote,
    dir: &str,
) -> Result<(), ToolError> {
    let quoted = shell_quote(dir);
    let output = remote
        .exec_command_capture(&format!("mkdir -p {quoted}"))
        .await
        .map_err(|error| ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: error.to_string(),
        })?;
    if output.exit_status == Some(0) {
        Ok(())
    } else {
        Err(ToolError::ExecutionFailed {
            tool: "target_resolver",
            reason: output.stderr,
        })
    }
}

pub(in crate::controller::ai_ops::app_bridge) fn shell_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}
