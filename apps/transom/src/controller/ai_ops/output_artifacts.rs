//! 工具输出工件的存储层持久化后端：将超长脱敏输出保存到 AI 沙箱目录，支持跨重启读取。

use std::sync::Arc;

use async_trait::async_trait;
use transom_ai::{OutputArtifactBackend, StoredOutputArtifact};
use transom_store::AiStore;

pub(in crate::controller::ai_ops) struct StoreOutputArtifactBackend {
    pub(in crate::controller::ai_ops) store: Arc<AiStore>,
}

#[async_trait]
impl OutputArtifactBackend for StoreOutputArtifactBackend {
    async fn save_artifact(
        &self,
        output_id: &str,
        tool_name: &str,
        text: &str,
    ) -> Result<(), String> {
        let store = self.store.clone();
        let output_id = output_id.to_owned();
        let tool_name = tool_name.to_owned();
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            store.save_tool_output_artifact(&output_id, &tool_name, &text)
        })
        .await
        .map_err(|err| format!("保存工具输出工件任务异常结束: {err}"))?
        .map_err(|err| err.to_string())
    }

    async fn load_artifact(&self, output_id: &str) -> Result<Option<StoredOutputArtifact>, String> {
        let store = self.store.clone();
        let output_id = output_id.to_owned();
        tokio::task::spawn_blocking(move || store.load_tool_output_artifact(&output_id))
            .await
            .map_err(|err| format!("读取工具输出工件任务异常结束: {err}"))?
            .map_err(|err| err.to_string())
            .map(|maybe| maybe.map(|(tool_name, text)| StoredOutputArtifact { tool_name, text }))
    }
}
