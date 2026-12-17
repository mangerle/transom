//! 安全护栏、工具风险分级与审批策略引擎。
//!
//! 设计原理（Why）：
//! - 运维场景要求“只读巡检尽量免打扰、写操作有护栏、高危与生产环境强兜底”；
//! - 策略判定收敛为纯函数 [`evaluate_policy`]，可在脱离 UI 和网络的单测中穷举验证。

use serde::{Deserialize, Serialize};
pub use transom_core::HostProtection;

use crate::approval::{ApprovalGrantStore, ApprovalScope};

/// 运行中发送新消息的默认行为。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningMessageBehavior {
    /// 排队等待：当前任务完成后按 FIFO 自动依次发送。
    #[default]
    Queue,
    /// 中途引导（Steer）：不停止当前命令，在下一个推理/工具节点前注入为补充指令。
    Steer,
    /// 立即打断并发送：取消当前运行并立即执行新消息。
    Interrupt,
}

/// AI 面板的默认目标作用域模式（新建/启动时的初始作用域）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultTargetScope {
    /// 跟随当前活动终端标签页。
    #[default]
    FollowActiveTab,
    /// 仅全局（不绑定特定主机）。
    GlobalOnly,
}

impl RunningMessageBehavior {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Queue => "排队等待",
            Self::Steer => "中途引导",
            Self::Interrupt => "打断并发送",
        }
    }
}

/// 全局/会话命令执行模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// 手动确认：除纯只读工具外均需人工确认（出厂默认）。
    #[default]
    Manual,
    /// 只读自动：纯只读探测命令（如 df/free/ps/systemctl status）自动放行，写操作仍审批。
    SafeReadAuto,
    /// 自动执行：常规写命令在非生产/非只读主机上自动放行，高危与传输仍强制确认。
    Auto,
    /// 全部允许：除只读保护主机外，自动放行所有读写、高危与外部 Agent 权限请求。
    AllowAll,
}

impl ExecutionMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Manual => "手动确认",
            Self::SafeReadAuto => "只读自动",
            Self::Auto => "自动执行",
            Self::AllowAll => "全部允许",
        }
    }
}

/// 工具调用的动态风险等级。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    /// 纯只读且无隐私泄漏风险（如查询磁盘、负载、容器列表、OSC 133 块）。
    SafeRead,
    /// 只读但可能涉及隐私或敏感路径（如读取当前终端屏幕、读取密钥路径）。
    SensitiveRead,
    /// 会修改系统或配置状态（如写文件、重启服务、创建端口转发）。
    Write,
    /// 高危破坏性操作（如 rm -rf / mkfs / dd / shutdown / chmod -R）。
    Destructive,
}

impl ToolRisk {
    pub fn label(&self) -> &'static str {
        match self {
            Self::SafeRead => "只读",
            Self::SensitiveRead => "敏感只读",
            Self::Write => "变更操作",
            Self::Destructive => "高危操作",
        }
    }
}

/// 策略引擎的最终裁决。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    /// 直接放行执行。
    Allow,
    /// 挂起等待用户通过审批卡片确认。
    RequireApproval,
    /// 硬拦截并向模型反馈原因。
    Deny { reason: String },
}

/// 根据主机保护级别、执行模式与工具风险给出策略裁决。
pub fn evaluate_policy(
    protection: HostProtection,
    mode: ExecutionMode,
    risk: ToolRisk,
    force_confirm: bool,
) -> PolicyDecision {
    if protection == HostProtection::ReadOnly
        && matches!(risk, ToolRisk::Write | ToolRisk::Destructive)
    {
        return PolicyDecision::Deny {
            reason: "当前主机处于只读保护模式，已拦截所有写操作与高危变更".to_owned(),
        };
    }

    if mode == ExecutionMode::AllowAll {
        return PolicyDecision::Allow;
    }

    if force_confirm || risk == ToolRisk::Destructive {
        return PolicyDecision::RequireApproval;
    }

    match (protection, mode, risk) {
        (_, _, ToolRisk::SafeRead) => match mode {
            ExecutionMode::Manual => PolicyDecision::RequireApproval,
            ExecutionMode::SafeReadAuto | ExecutionMode::Auto | ExecutionMode::AllowAll => {
                PolicyDecision::Allow
            }
        },
        (_, _, ToolRisk::SensitiveRead) => PolicyDecision::RequireApproval,
        (HostProtection::Production, _, ToolRisk::Write) => PolicyDecision::RequireApproval,
        (
            HostProtection::Normal,
            ExecutionMode::Auto | ExecutionMode::AllowAll,
            ToolRisk::Write,
        ) => PolicyDecision::Allow,
        (
            HostProtection::Normal,
            ExecutionMode::Manual | ExecutionMode::SafeReadAuto,
            ToolRisk::Write,
        ) => PolicyDecision::RequireApproval,
        (HostProtection::ReadOnly, _, _) | (_, _, ToolRisk::Destructive) => {
            PolicyDecision::RequireApproval
        }
    }
}

/// 多主机批量执行的最大允许主机数。
pub const MAX_BULK_TARGETS: usize = 20;

/// 针对多主机批量执行工具（`remote_exec_bulk`）的策略裁决。
///
/// 返回 `(裁决结果, 是否强制每次重新人工确认)`：
/// - 目标为空或超过 20 台直接拒绝；
/// - 敏感只读与单主机策略一样需要人工确认，不能在自动模式下降级为普通只读；
/// - 写/高危操作若目标中包含任意只读保护主机，整批拒绝；
/// - 写/高危操作在非 `AllowAll` 模式下强制每次重新弹窗审批（`requires_fresh_approval = true`）；
///   在显式选择 `AllowAll` 且无只读保护主机时直接放行。
pub fn evaluate_bulk_policy(
    targets: &[HostProtection],
    mode: ExecutionMode,
    risk: ToolRisk,
) -> (PolicyDecision, bool) {
    if targets.is_empty() || targets.len() > MAX_BULK_TARGETS {
        return (
            PolicyDecision::Deny {
                reason: format!(
                    "批量执行目标数量必须在 1..={MAX_BULK_TARGETS} 台之间（当前 {} 台）",
                    targets.len()
                ),
            },
            false,
        );
    }

    if matches!(risk, ToolRisk::Write | ToolRisk::Destructive) {
        if targets.contains(&HostProtection::ReadOnly) {
            return (
                PolicyDecision::Deny {
                    reason: "批量执行目标中包含只读保护主机，已整批拦截写操作与高危变更".to_owned(),
                },
                false,
            );
        }
        if mode == ExecutionMode::AllowAll {
            return (PolicyDecision::Allow, false);
        }
        return (PolicyDecision::RequireApproval, true);
    }

    let decision = match risk {
        ToolRisk::SensitiveRead if mode != ExecutionMode::AllowAll => {
            PolicyDecision::RequireApproval
        }
        ToolRisk::SafeRead | ToolRisk::SensitiveRead => match mode {
            ExecutionMode::Manual => PolicyDecision::RequireApproval,
            ExecutionMode::SafeReadAuto | ExecutionMode::Auto | ExecutionMode::AllowAll => {
                PolicyDecision::Allow
            }
        },
        ToolRisk::Write | ToolRisk::Destructive => unreachable!("写与高危风险已在上方处理"),
    };
    (decision, false)
}

pub use crate::policy_rules::{
    BlockingCommandHit, ShellCommandAssessment, assess_shell_command, classify_shell_command,
    detect_blocking_command, format_blocking_command_hint,
};

/// 统一策略裁决输入上下文（供内置 `Gate` 与外部 ACP 权限协商共用）。
pub struct CommandPolicyContext<'a> {
    pub protection: HostProtection,
    pub mode: ExecutionMode,
    pub plan_mode: bool,
    pub base_risk: ToolRisk,
    pub force_confirm: bool,
    pub command: Option<&'a str>,
    pub exec_policy_rules: &'a [crate::exec_policy::ExecPolicyRule],
    pub approval_scope: &'a ApprovalScope,
    pub approval_grants: &'a ApprovalGrantStore,
}

/// 统一效果策略请求：供内置 Gate、ACP 权限协商与反向 MCP 共用。
pub struct EffectPolicyRequest<'a> {
    pub protection: HostProtection,
    pub mode: ExecutionMode,
    pub plan_mode: bool,
    pub base_risk: ToolRisk,
    pub force_confirm: bool,
    pub command: Option<&'a str>,
    pub exec_policy_rules: &'a [crate::exec_policy::ExecPolicyRule],
    pub approval_scope: &'a ApprovalScope,
    pub approval_grants: &'a ApprovalGrantStore,
    /// 多主机批量目标保护级别列表；单目标为 `None`。
    pub bulk_protections: Option<&'a [HostProtection]>,
    /// 是否在 AllowAll 模式下仍让显式 Ask 规则与不确定命令强制确认（外部 MCP 使用）。
    pub ask_wins_over_allow_all: bool,
}

/// 统一效果策略裁决结果（含最终风险等级与是否每次重新确认）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectPolicyOutcome {
    pub decision: PolicyDecision,
    pub requires_fresh_approval: bool,
    pub risk: ToolRisk,
}

/// 统一计算单工具与多主机批量调用的策略裁决。
///
/// 设计原理（Why）：内置 Agent、ACP 权限请求与外部 MCP 必须共享同一套命令链解析、
/// Ask/Allow/Deny 规则、授权前缀与只读规划护栏，避免三套策略入口逐渐漂移。
pub fn evaluate_effect_policy(req: EffectPolicyRequest<'_>) -> EffectPolicyOutcome {
    if req.plan_mode && matches!(req.base_risk, ToolRisk::Write | ToolRisk::Destructive) {
        return EffectPolicyOutcome {
            decision: PolicyDecision::Deny {
                reason: "当前处于只读规划（Plan）模式，已拦截变更操作。请仅执行只读探测，并通过 `update_plan` 输出完整方案等待用户确认后再执行。".to_owned(),
            },
            requires_fresh_approval: false,
            risk: req.base_risk,
        };
    }

    let mut effective_risk = req.base_risk;
    let mut chain_allowlisted = false;
    let mut explicit_ask = false;
    let mut chain_requires_confirmation = false;
    let mut default_confirm = req.force_confirm;

    if let Some(cmd) = req.command {
        let chain = crate::exec_policy::evaluate_command_chain(
            cmd,
            req.exec_policy_rules,
            req.approval_grants,
            req.approval_scope,
        );
        if let Some(denied) = chain.denied_reason {
            return EffectPolicyOutcome {
                decision: PolicyDecision::Deny { reason: denied },
                requires_fresh_approval: false,
                risk: effective_risk,
            };
        }
        if chain.worst_risk > effective_risk {
            effective_risk = chain.worst_risk;
        }
        chain_allowlisted = chain.all_allowlisted;
        explicit_ask = chain.force_ask;
        chain_requires_confirmation = chain.requires_confirmation;
        default_confirm = default_confirm || chain.requires_confirmation;
        if req.plan_mode && matches!(effective_risk, ToolRisk::Write | ToolRisk::Destructive) {
            return EffectPolicyOutcome {
                decision: PolicyDecision::Deny {
                    reason: "当前处于只读规划（Plan）模式，已拦截变更命令。".to_owned(),
                },
                requires_fresh_approval: false,
                risk: effective_risk,
            };
        }
    }

    if explicit_ask && (req.mode != ExecutionMode::AllowAll || req.ask_wins_over_allow_all) {
        return EffectPolicyOutcome {
            decision: PolicyDecision::RequireApproval,
            requires_fresh_approval: req.bulk_protections.is_some(),
            risk: effective_risk,
        };
    }

    if let Some(protections) = req.bulk_protections {
        let (mut decision, mut fresh) = evaluate_bulk_policy(protections, req.mode, effective_risk);
        let confirmation_required =
            req.force_confirm || chain_requires_confirmation || explicit_ask;
        if decision == PolicyDecision::Allow
            && confirmation_required
            && (req.mode != ExecutionMode::AllowAll || req.ask_wins_over_allow_all)
        {
            decision = PolicyDecision::RequireApproval;
            fresh = true;
        }
        return EffectPolicyOutcome {
            decision,
            requires_fresh_approval: fresh,
            risk: effective_risk,
        };
    }

    let base = evaluate_policy(req.protection, req.mode, effective_risk, default_confirm);
    let decision = if base == PolicyDecision::RequireApproval
        && chain_allowlisted
        && req.protection != HostProtection::ReadOnly
        && effective_risk != ToolRisk::Destructive
    {
        PolicyDecision::Allow
    } else {
        base
    };
    EffectPolicyOutcome {
        decision,
        requires_fresh_approval: false,
        risk: effective_risk,
    }
}

/// 统一计算单次工具/命令调用的策略裁决结果。
pub fn evaluate_command_policy(ctx: &CommandPolicyContext<'_>) -> PolicyDecision {
    evaluate_effect_policy(EffectPolicyRequest {
        protection: ctx.protection,
        mode: ctx.mode,
        plan_mode: ctx.plan_mode,
        base_risk: ctx.base_risk,
        force_confirm: ctx.force_confirm,
        command: ctx.command,
        exec_policy_rules: ctx.exec_policy_rules,
        approval_scope: ctx.approval_scope,
        approval_grants: ctx.approval_grants,
        bulk_protections: None,
        ask_wins_over_allow_all: false,
    })
    .decision
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
