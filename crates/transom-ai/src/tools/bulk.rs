//! 多主机工具的统一目标选择与保护级别聚合。
//!
//! 设计原理（Why）：
//! - 风险评估、策略门和实际执行必须操作完全相同的目标集合，否则审批展示的主机
//!   与真实执行主机可能不一致；
//! - 主机名和 session ID 都是稳定的用户可见标识，保留二者兼容语义，但每次选择必须
//!   唯一命中，未知或歧义标识一律失败关闭。

use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use super::RemoteExecutor;
use transom_ai_contracts::error::ToolError;
use transom_ai_contracts::policy::HostProtection;

/// 已授权加入多主机协同 Scope 的单个远端目标。
#[derive(Clone)]
pub struct BulkHostTarget {
    pub session_id: String,
    pub host_name: String,
    pub login: String,
    pub protection: HostProtection,
    pub executor: Arc<dyn RemoteExecutor>,
}

#[derive(Debug, Default, Deserialize)]
struct BulkTargetSelection {
    #[serde(default)]
    host_names: Vec<String>,
}

fn matches_identifier(target: &BulkHostTarget, wanted: &str) -> bool {
    target.host_name == wanted || target.session_id == wanted
}

fn resolve_one<'a>(
    hosts: &'a [BulkHostTarget],
    wanted: &str,
) -> Result<&'a BulkHostTarget, ToolError> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(ToolError::InvalidArguments {
            tool: "bulk_target",
            reason: "主机标识不能为空".to_owned(),
        });
    }

    let mut matches = hosts
        .iter()
        .filter(|target| matches_identifier(target, wanted));
    let Some(target) = matches.next() else {
        return Err(ToolError::PolicyDenied {
            reason: format!("主机 `{wanted}` 不在当前会话已授权的多主机协同 Scope 内"),
        });
    };
    if matches.next().is_some() {
        return Err(ToolError::InvalidArguments {
            tool: "bulk_target",
            reason: format!(
                "主机标识 `{wanted}` 同时匹配多个协同目标，请改用唯一的主机名或会话 ID"
            ),
        });
    }
    Ok(target)
}

/// 解析单个主机名或 session ID。
///
/// # Errors
/// 标识为空、未命中或匹配多个目标时返回 [`ToolError`]。
pub(crate) fn resolve_target<'a>(
    hosts: &'a [BulkHostTarget],
    wanted: &str,
) -> Result<&'a BulkHostTarget, ToolError> {
    resolve_one(hosts, wanted)
}

/// 按请求顺序选择去重后的目标列表；空列表表示全部已授权目标。
///
/// # Errors
/// 任一项为空、未命中或匹配多个目标时返回 [`ToolError`]。
pub(crate) fn resolve_targets<'a>(
    hosts: &'a [BulkHostTarget],
    requested: &[String],
) -> Result<Vec<&'a BulkHostTarget>, ToolError> {
    if requested.is_empty() {
        return Ok(hosts.iter().collect());
    }

    let mut selected = Vec::with_capacity(requested.len());
    for wanted in requested {
        let target = resolve_one(hosts, wanted)?;
        if !selected
            .iter()
            .any(|existing: &&BulkHostTarget| existing.session_id == target.session_id)
        {
            selected.push(target);
        }
    }
    Ok(selected)
}

/// 从外部工具参数中解析并选择批量目标。
///
/// 内置 Agent、策略门与反向 MCP 必须共同调用本函数，确保 `host_names` 的
/// 类型校验、主机名/session ID 匹配、去重与最终执行集合完全一致。
///
/// # Errors
/// `host_names` 类型非法，或任一目标为空、未命中、存在歧义时返回 [`ToolError`]。
pub fn resolve_bulk_targets<'a>(
    hosts: &'a [BulkHostTarget],
    parsed: &Value,
) -> Result<Vec<&'a BulkHostTarget>, ToolError> {
    let selection =
        serde_json::from_value::<BulkTargetSelection>(parsed.clone()).map_err(|err| {
            ToolError::InvalidArguments {
                tool: "remote_exec_bulk",
                reason: format!("解析 host_names 失败: {err}"),
            }
        })?;
    resolve_targets(hosts, &selection.host_names)
}

/// 聚合目标中的最高保护级别。
pub(crate) fn worst_protection(targets: &[&BulkHostTarget]) -> HostProtection {
    if targets
        .iter()
        .any(|target| target.protection == HostProtection::ReadOnly)
    {
        HostProtection::ReadOnly
    } else if targets
        .iter()
        .any(|target| target.protection == HostProtection::Production)
    {
        HostProtection::Production
    } else {
        HostProtection::Normal
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use super::{BulkHostTarget, resolve_bulk_targets, resolve_targets, worst_protection};
    use crate::tools::{ExecCommandResult, RemoteExecutor};
    use transom_ai_contracts::error::ToolError;
    use transom_ai_contracts::policy::{
        ExecutionMode, HostProtection, PolicyDecision, ToolRisk, evaluate_bulk_policy,
    };

    struct NoopExecutor;

    #[async_trait]
    impl RemoteExecutor for NoopExecutor {
        async fn exec(
            &self,
            _command: &str,
            _timeout: Duration,
            _cancel: CancellationToken,
        ) -> Result<ExecCommandResult, ToolError> {
            Ok(ExecCommandResult {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: 0,
            })
        }
    }

    fn target(session_id: &str, host_name: &str, protection: HostProtection) -> BulkHostTarget {
        BulkHostTarget {
            session_id: session_id.to_owned(),
            host_name: host_name.to_owned(),
            login: "ops@example.com:22".to_owned(),
            protection,
            executor: Arc::new(NoopExecutor),
        }
    }

    #[test]
    fn mixed_host_name_and_session_id_resolve_to_the_same_policy_targets() {
        let hosts = vec![
            target("s-prod", "prod-01", HostProtection::Production),
            target("s-readonly", "readonly-01", HostProtection::ReadOnly),
            target("s-normal", "normal-01", HostProtection::Normal),
        ];
        let parsed = json!({ "host_names": ["prod-01", "s-readonly"] });
        let selected = resolve_bulk_targets(&hosts, &parsed).expect("混合标识应解析成功");

        assert_eq!(
            selected
                .iter()
                .map(|target| target.session_id.as_str())
                .collect::<Vec<_>>(),
            ["s-prod", "s-readonly"]
        );
        assert_eq!(worst_protection(&selected), HostProtection::ReadOnly);
        let protections = selected
            .iter()
            .map(|target| target.protection)
            .collect::<Vec<_>>();
        let (decision, fresh_confirmation) =
            evaluate_bulk_policy(&protections, ExecutionMode::Auto, ToolRisk::Write);
        assert!(matches!(decision, PolicyDecision::Deny { .. }));
        assert!(!fresh_confirmation);
    }

    #[test]
    fn duplicate_identifiers_are_deduplicated_in_request_order() {
        let hosts = vec![
            target("s-1", "host-1", HostProtection::Normal),
            target("s-2", "host-2", HostProtection::Normal),
        ];
        let requested = vec!["s-2".to_owned(), "host-1".to_owned(), "s-2".to_owned()];
        let selected = resolve_targets(&hosts, &requested).expect("重复标识应去重");
        assert_eq!(
            selected
                .iter()
                .map(|target| target.session_id.as_str())
                .collect::<Vec<_>>(),
            ["s-2", "s-1"]
        );
    }

    #[test]
    fn unknown_and_ambiguous_targets_fail_closed() {
        let hosts = vec![
            target("host-2", "host-1", HostProtection::Normal),
            target("host-1", "host-3", HostProtection::Normal),
        ];
        assert!(resolve_targets(&hosts, &["missing".to_owned()]).is_err());
        assert!(resolve_targets(&hosts, &["host-1".to_owned()]).is_err());
        assert!(resolve_bulk_targets(&hosts, &json!({ "host_names": [42] })).is_err());
    }
}
