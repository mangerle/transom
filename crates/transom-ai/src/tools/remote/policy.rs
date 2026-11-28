//! 远端命令、终端读取与主机记忆工具的策略评估。

use super::{GetRecentBlocksTool, ProposeHostMemoryTool, ReadTerminalTool, RemoteExecTool};
use crate::tools::policy::{fixed_assessment, impl_fixed_tool_policy};
use crate::tools::{
    ResolvedToolTarget, ToolMetadata, ToolPolicy, ToolRiskAssessment, ToolRuntimeContext,
};
use transom_ai_contracts::policy::ToolRisk;

impl ToolPolicy for RemoteExecTool {
    fn assess_policy(
        args: &Self::Args,
        _args_json: &str,
        _ctx: &ToolRuntimeContext,
        target: &ResolvedToolTarget,
    ) -> ToolRiskAssessment {
        let assessment = transom_ai_contracts::policy::assess_shell_command(&args.command);
        let title = if args
            .target
            .as_deref()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("local"))
        {
            "执行本机 Shell 命令"
        } else {
            "执行远端 Shell 命令"
        };
        let detail = match args.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()) {
            Some(cwd) => format!("工作目录: {cwd}\n命令: {}", args.command),
            None => args.command.clone(),
        };
        fixed_assessment(
            Self::NAME,
            assessment.risk,
            assessment.requires_confirmation,
            title,
            detail,
            target,
        )
    }
}

impl_fixed_tool_policy!(
    GetRecentBlocksTool,
    ToolRisk::SafeRead,
    false,
    "读取最近命令块",
    "读取当前会话最近的 OSC 133 命令执行记录"
);

impl ToolPolicy for ReadTerminalTool {
    fn assess_policy(
        args: &Self::Args,
        _args_json: &str,
        _ctx: &ToolRuntimeContext,
        target: &ResolvedToolTarget,
    ) -> ToolRiskAssessment {
        fixed_assessment(
            Self::NAME,
            ToolRisk::SensitiveRead,
            true,
            "读取终端屏幕输出",
            format!("读取当前终端末尾 {} 行内容", args.lines),
            target,
        )
    }
}

impl ToolPolicy for ProposeHostMemoryTool {
    fn assess_policy(
        args: &Self::Args,
        _args_json: &str,
        _ctx: &ToolRuntimeContext,
        target: &ResolvedToolTarget,
    ) -> ToolRiskAssessment {
        fixed_assessment(
            Self::NAME,
            ToolRisk::Write,
            true,
            "记录主机长期记忆",
            args.fact.clone(),
            target,
        )
    }
}
