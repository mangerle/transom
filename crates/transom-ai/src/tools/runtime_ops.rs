//! 主机运行时快照采集与容器诊断运维工具。

use std::sync::Arc;
use std::time::Instant;

use rig_agent::tool::{Tool, ToolContext, ToolExecutionError};
use serde::Deserialize;
use serde_json::json;

use super::policy::impl_fixed_tool_policy;
use super::{ToolRuntimeContext, to_rig_err};
use transom_ai_contracts::error::ToolError;
use transom_ai_contracts::policy::ToolRisk;

#[derive(Deserialize)]
pub struct EmptyArgs {}

/// 采集当前主机系统指标与容器概览的只读工具。
pub struct InspectHostRuntimeTool {
    ctx: Arc<ToolRuntimeContext>,
}

impl InspectHostRuntimeTool {
    pub fn new(ctx: impl Into<Arc<ToolRuntimeContext>>) -> Self {
        Self { ctx: ctx.into() }
    }
}

impl super::ToolMetadata for InspectHostRuntimeTool {
    const NAME: &'static str = "inspect_host_runtime";

    fn static_description() -> &'static str {
        "只读采集当前绑定主机的 CPU、内存、负载、磁盘占用及运行中容器概览。"
    }

    fn static_parameters() -> serde_json::Value {
        json!({ "type": "object", "properties": {} })
    }
}

impl Tool for InspectHostRuntimeTool {
    const NAME: &'static str = "inspect_host_runtime";
    type Error = ToolExecutionError;
    type Args = EmptyArgs;
    type Output = String;

    fn description(&self) -> String {
        <Self as super::ToolMetadata>::static_description().to_owned()
    }

    fn parameters(&self) -> serde_json::Value {
        <Self as super::ToolMetadata>::static_parameters()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _args: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        let inspector = self
            .ctx
            .caps
            .runtime_inspector
            .as_ref()
            .ok_or_else(|| to_rig_err(ToolError::NoActiveSession))?;
        let started = Instant::now();
        let snapshot = inspector
            .host_runtime_snapshot_with_io(&self.ctx.io_context())
            .await
            .map_err(to_rig_err)?;
        let clipped = self.ctx.format_tool_output(Self::NAME, &snapshot).await;
        self.ctx
            .record_outcome_card(
                super::ToolCardMeta::new(
                    Self::NAME,
                    ToolRisk::SafeRead,
                    "采集主机运行时快照",
                    started.elapsed().as_millis() as u64,
                ),
                clipped.clone(),
                true,
            )
            .await;
        Ok(clipped)
    }
}

impl_fixed_tool_policy!(
    InspectHostRuntimeTool,
    ToolRisk::SafeRead,
    false,
    "采集主机运行状态快照",
    "获取 CPU、内存、磁盘概览"
);
