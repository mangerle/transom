//! 工具策略评估的唯一注册表。
//!
//! 设计原理（Why）：策略门必须先使用与执行器相同的强类型参数解析结果，再计算风险。
//! 每个工具通过 [`ToolPolicy`] 声明自己的评估逻辑，注册表只负责按工具名反序列化一次并分派；
//! 未知工具或非法参数一律失败关闭，禁止策略层依赖 `Value` 字段猜测。

use rig_agent::tool::Tool;
use serde_json::Value;

use super::{
    ApprovalSummary, ResolvedToolTarget, ToolMetadata, ToolRiskAssessment, ToolRuntimeContext,
    app_tools, app_tools_dev, compare, delegate, extra, ops, plan, remote, runtime_ops, skill_tool,
};
use transom_ai_contracts::policy::ToolRisk;

/// 工具参数对应的策略评估契约。
pub trait ToolPolicy: ToolMetadata + Tool {
    /// 使用与执行器相同的参数类型计算风险与审批摘要。
    fn assess_policy(
        args: &Self::Args,
        args_json: &str,
        ctx: &ToolRuntimeContext,
        target: &ResolvedToolTarget,
    ) -> ToolRiskAssessment;
}

/// 根据工具名与参数 JSON 判定风险与审批摘要。
pub fn assess_tool_call(
    tool_name: &str,
    args_json: &str,
    ctx: &ToolRuntimeContext,
    target: &ResolvedToolTarget,
) -> ToolRiskAssessment {
    let parsed = match serde_json::from_str::<Value>(args_json) {
        Ok(parsed) => parsed,
        Err(error) => {
            return invalid_args_assessment(
                tool_name,
                args_json,
                target,
                format!("工具参数不是合法 JSON: {error}"),
            );
        }
    };
    assess_tool_call_value(tool_name, &parsed, args_json, ctx, target)
}

/// 基于已解析 JSON 值判定风险与审批摘要。
pub fn assess_tool_call_value(
    tool_name: &str,
    parsed: &Value,
    args_json: &str,
    ctx: &ToolRuntimeContext,
    target: &ResolvedToolTarget,
) -> ToolRiskAssessment {
    macro_rules! try_tool {
        ($tool_ty:path) => {
            if tool_name == <$tool_ty as ToolMetadata>::NAME {
                return assess_typed::<$tool_ty>(parsed, args_json, ctx, target);
            }
        };
    }
    for_each_tool_policy!(try_tool);

    ToolRiskAssessment {
        risk: ToolRisk::Write,
        force_confirm: true,
        summary: ApprovalSummary {
            tool_name: tool_name.to_owned(),
            host_label: target.label.clone(),
            protection: target.protection,
            risk: ToolRisk::Write,
            title: format!("外部/扩展工具: {tool_name}"),
            detail: args_json.to_owned(),
            diff_preview: None,
            requires_fresh_approval: false,
        },
    }
}

fn assess_typed<T: ToolPolicy>(
    parsed: &Value,
    args_json: &str,
    ctx: &ToolRuntimeContext,
    target: &ResolvedToolTarget,
) -> ToolRiskAssessment {
    match serde_json::from_value::<T::Args>(parsed.clone()) {
        Ok(args) => T::assess_policy(&args, args_json, ctx, target),
        Err(error) => invalid_args_assessment(
            <T as ToolMetadata>::NAME,
            args_json,
            target,
            format!("工具参数解析失败: {error}"),
        ),
    }
}

pub(crate) fn invalid_args_assessment(
    tool_name: &str,
    args_json: &str,
    target: &ResolvedToolTarget,
    reason: String,
) -> ToolRiskAssessment {
    ToolRiskAssessment {
        risk: ToolRisk::Destructive,
        force_confirm: true,
        summary: ApprovalSummary {
            tool_name: tool_name.to_owned(),
            host_label: "参数解析失败".to_owned(),
            protection: target.protection,
            risk: ToolRisk::Destructive,
            title: format!("{tool_name} 参数解析失败"),
            detail: format!("{reason}\n参数: {args_json}"),
            diff_preview: None,
            requires_fresh_approval: true,
        },
    }
}

/// 构造固定风险等级的工具审批摘要。
pub(crate) fn fixed_assessment(
    tool_name: &str,
    risk: ToolRisk,
    force_confirm: bool,
    title: impl Into<String>,
    detail: impl Into<String>,
    target: &ResolvedToolTarget,
) -> ToolRiskAssessment {
    ToolRiskAssessment {
        risk,
        force_confirm,
        summary: ApprovalSummary {
            tool_name: tool_name.to_owned(),
            host_label: target.label.clone(),
            protection: target.protection,
            risk,
            title: title.into(),
            detail: detail.into(),
            diff_preview: None,
            requires_fresh_approval: false,
        },
    }
}

macro_rules! impl_fixed_tool_policy {
    ($tool_ty:ty, $risk:expr, $force:expr, $title:expr, $detail:expr) => {
        impl $crate::tools::ToolPolicy for $tool_ty {
            fn assess_policy(
                _args: &Self::Args,
                _args_json: &str,
                _ctx: &$crate::tools::ToolRuntimeContext,
                target: &$crate::tools::ResolvedToolTarget,
            ) -> $crate::tools::ToolRiskAssessment {
                $crate::tools::policy::fixed_assessment(
                    Self::NAME,
                    $risk,
                    $force,
                    $title,
                    $detail,
                    target,
                )
            }
        }
    };
}

pub(crate) use impl_fixed_tool_policy;

/// 构造软件动作工具的审批摘要。
pub(crate) fn app_action_assessment(
    tool_name: &str,
    action: &str,
    args_json: &str,
    contains_secret: bool,
    target: &ResolvedToolTarget,
    risk: ToolRisk,
) -> ToolRiskAssessment {
    let detail = if contains_secret {
        "包含敏感参数（已脱敏）".to_owned()
    } else {
        args_json.to_owned()
    };
    let persistent_memory_mutation = tool_name == "ai_memory_skills"
        && matches!(
            action,
            "append_memory" | "replace_memory" | "save_skill" | "delete_skill"
        );
    let force_confirm = risk == ToolRisk::Destructive
        || persistent_memory_mutation
        || (tool_name == "container_workspace"
            && matches!(action, "create_and_start_container" | "deploy_compose_yaml"));
    ToolRiskAssessment {
        risk,
        force_confirm,
        summary: ApprovalSummary {
            tool_name: tool_name.to_owned(),
            host_label: target.label.clone(),
            protection: target.protection,
            risk,
            title: format!("软件操作 {tool_name} · {action}"),
            detail,
            diff_preview: None,
            requires_fresh_approval: false,
        },
    }
}

macro_rules! for_each_tool_policy {
    ($callback:ident) => {
        $callback!(remote::RemoteExecTool);
        $callback!(remote::GetRecentBlocksTool);
        $callback!(remote::ReadTerminalTool);
        $callback!(remote::ProposeHostMemoryTool);
        $callback!(extra::ReadToolOutputTool);
        $callback!(extra::RemoteExecBulkTool);
        $callback!(extra::PortForwardTool);
        $callback!(ops::RemoteFsTool);
        $callback!(ops::TransferFileTool);
        $callback!(compare::CompareHostsTool);
        $callback!(delegate::DelegateTaskTool);
        $callback!(plan::UpdatePlanTool);
        $callback!(plan::RequestUserInputTool);
        $callback!(plan::SearchKnowledgeTool);
        $callback!(runtime_ops::InspectHostRuntimeTool);
        $callback!(runtime_ops::ContainerOpsTool);
        $callback!(skill_tool::LoadSkillTool);
        $callback!(app_tools::SessionCatalogTool);
        $callback!(app_tools::WorkspaceControlTool);
        $callback!(app_tools::SftpTransferTool);
        $callback!(app_tools::HostMonitorTool);
        $callback!(app_tools::PortForwardOpsTool);
        $callback!(app_tools_dev::ContainerWorkspaceTool);
        $callback!(app_tools_dev::GitWorkspaceTool);
        $callback!(app_tools_dev::ApiClientTool);
        $callback!(app_tools_dev::AppSettingsOpsTool);
        $callback!(app_tools_dev::AiMemorySkillsTool);
    };
}

use for_each_tool_policy;

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::assess_tool_call;
    use crate::tools::{
        ResolvedToolTarget, ToolRuntimeContext, app_tools, app_tools_dev, compare, delegate, extra,
        ops, plan, remote, runtime_ops, skill_tool,
    };
    use transom_ai_contracts::policy::{HostProtection, ToolRisk};
    use transom_ai_contracts::session::SessionScope;

    fn context() -> ToolRuntimeContext {
        let (events, _receiver) = mpsc::channel(4);
        ToolRuntimeContext::minimal(SessionScope::Global, events, CancellationToken::new())
    }

    fn target() -> ResolvedToolTarget {
        ResolvedToolTarget::new(
            Some("prod-01".to_owned()),
            "prod-01",
            HostProtection::Production,
        )
    }

    #[test]
    fn typed_remote_command_keeps_dynamic_risk_and_target_protection() {
        let args = json!({ "command": "curl -o /tmp/body https://example.com" }).to_string();
        let assessment = assess_tool_call("remote_exec", &args, &context(), &target());
        assert_eq!(assessment.risk, ToolRisk::Write);
        assert!(assessment.force_confirm);
        assert_eq!(assessment.summary.protection, HostProtection::Production);
    }

    #[test]
    fn invalid_typed_arguments_and_targets_fail_closed() {
        let invalid = assess_tool_call("remote_exec", "{}", &context(), &target());
        assert_eq!(invalid.risk, ToolRisk::Destructive);
        assert!(invalid.force_confirm);

        let bulk_args = json!({
            "command": "uptime",
            "host_names": ["missing-host"]
        })
        .to_string();
        let invalid_target =
            assess_tool_call("remote_exec_bulk", &bulk_args, &context(), &target());
        assert_eq!(invalid_target.risk, ToolRisk::Destructive);
        assert!(invalid_target.force_confirm);
    }

    #[test]
    fn app_tools_use_action_risk_and_sensitive_redaction() {
        let create = json!({ "action": "create", "name": "prod" }).to_string();
        let assessment = assess_tool_call("session_catalog", &create, &context(), &target());
        assert_eq!(assessment.risk, ToolRisk::Write);

        let settings = json!({ "action": "export_backup", "passphrase": "secret" }).to_string();
        let assessment = assess_tool_call("app_settings_ops", &settings, &context(), &target());
        assert!(assessment.summary.detail.contains("已脱敏"));
        assert!(!assessment.summary.detail.contains("secret"));
    }

    #[test]
    fn every_declared_tool_policy_is_reachable_by_name() {
        macro_rules! assert_reachable {
            ($tool_ty:path) => {
                let name = <$tool_ty as crate::tools::ToolMetadata>::NAME;
                let assessment = assess_tool_call(name, "{}", &context(), &target());
                assert!(
                    !assessment.summary.title.starts_with("外部/扩展工具"),
                    "工具 {name} 未注册强类型策略评估"
                );
            };
        }
        for_each_tool_policy!(assert_reachable);
    }
}
