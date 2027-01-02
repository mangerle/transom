//! 远端主机运行状态的只读采集桥接。

use async_trait::async_trait;
use transom_ai::{RuntimeInspector, ToolError};
use transom_net::SshRemote;

/// 采集远端主机运行状态的轻量只读桥接。
pub(super) struct HostRuntimeBridge {
    pub(super) remote: SshRemote,
}

#[async_trait]
impl RuntimeInspector for HostRuntimeBridge {
    async fn host_runtime_snapshot(&self) -> Result<String, ToolError> {
        let script = "uname -a; uptime; free -m; df -hT -x tmpfs -x devtmpfs";
        let out = self
            .remote
            .exec_command_capture(script)
            .await
            .map_err(|err| ToolError::ExecutionFailed {
                tool: "inspect_host_runtime",
                reason: err.to_string(),
            })?;
        Ok(out.stdout)
    }
}

pub(super) fn shell_quote(raw: &str) -> String {
    let escaped = raw.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}
