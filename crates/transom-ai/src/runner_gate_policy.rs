//! Gate 效果策略裁决：把已解析的工具风险与命令交给统一效果策略引擎。

use crate::runner_gate::Gate;
use crate::tools::bulk::{resolve_bulk_targets, resolve_target};
use crate::tools::{ResolvedToolTarget, ToolRiskAssessment};
use transom_ai_contracts::policy::{
    EffectPolicyRequest, HostProtection, PolicyDecision, evaluate_effect_policy,
};

impl Gate {
    /// 结合命令链策略、批量主机策略与基础保护级别计算最终裁决。
    pub(crate) fn decide_policy(
        &self,
        tool_name: &str,
        parsed: &serde_json::Value,
        cmd_str: Option<&str>,
        assessment: &ToolRiskAssessment,
        target: &ResolvedToolTarget,
    ) -> PolicyDecision {
        let mode = *self.execution_mode.read();
        let command = match tool_name {
            "remote_exec" | "remote_exec_bulk" => cmd_str,
            "compare_hosts" if parsed["kind"].as_str() == Some("command") => {
                parsed["target"].as_str()
            }
            _ => None,
        };
        let grants = self.approval_grants.read();
        if tool_name == "remote_exec_bulk" || tool_name == "compare_hosts" {
            let selected = if tool_name == "remote_exec_bulk" {
                resolve_bulk_targets(&self.tool_ctx.bulk_hosts, parsed)
            } else {
                let target_a = parsed["host_a"].as_str().unwrap_or("");
                let target_b = parsed["host_b"].as_str().unwrap_or("");
                resolve_target(&self.tool_ctx.bulk_hosts, target_a).and_then(|target_a| {
                    resolve_target(&self.tool_ctx.bulk_hosts, target_b)
                        .map(|target_b| vec![target_a, target_b])
                })
            };
            let selected = match selected {
                Ok(selected) => selected,
                Err(err) => {
                    return PolicyDecision::Deny {
                        reason: format!("多主机目标解析失败: {err}"),
                    };
                }
            };
            let protections: Vec<HostProtection> =
                selected.iter().map(|target| target.protection).collect();
            return evaluate_effect_policy(EffectPolicyRequest {
                protection: target.protection,
                mode,
                plan_mode: self.plan_mode,
                base_risk: assessment.risk,
                force_confirm: assessment.force_confirm,
                command,
                exec_policy_rules: &self.exec_policy_rules,
                approval_scope: &self.approval_scope,
                approval_grants: &grants,
                bulk_protections: Some(&protections),
                ask_wins_over_allow_all: false,
            })
            .decision;
        }

        let approval_scope = self
            .approval_scope
            .with_target(target.host_id.clone(), target.protection);
        evaluate_effect_policy(EffectPolicyRequest {
            protection: target.protection,
            mode,
            plan_mode: self.plan_mode,
            base_risk: assessment.risk,
            force_confirm: assessment.force_confirm,
            command,
            exec_policy_rules: &self.exec_policy_rules,
            approval_scope: &approval_scope,
            approval_grants: &grants,
            bulk_protections: None,
            ask_wins_over_allow_all: false,
        })
        .decision
    }
}
