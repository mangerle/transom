//! 软件领域全局工具（设置/备份/同步、AI 记忆与技能）。

use std::sync::Arc;

use rig_agent::tool::{Tool, ToolContext, ToolExecutionError};
use serde_json::{Value, json};

use super::ToolRuntimeContext;
use super::app_tools::{AppActionArgs, define_app_tool, invoke_app_tool};
use transom_ai_contracts::policy::ToolRisk;

define_app_tool! {
    /// 领域 9：快捷指令（Snippets）、设置、云同步与加密备份。
    pub struct AppSettingsOpsTool {
        tool_name: "app_settings_ops",
        actions: [
            "list_snippets", "save_snippet", "delete_snippet",
            "get_settings", "update_settings",
            "sync_status", "sync_push", "sync_pull", "export_backup"
        ],
        description: "管理快捷指令、应用设置、云同步与加密备份：list_snippets / save_snippet / delete_snippet / \
         get_settings / update_settings / sync_status / sync_push / sync_pull / export_backup。",
        schema_props: json!({
            "snippet_id": { "type": "string" },
            "name": { "type": "string" },
            "command": { "type": "string" },
            "group": { "type": "string" },
            "language": { "type": "string" },
            "theme": { "type": "string" },
            "output_path": { "type": "string", "description": "export_backup 目标文件路径" },
            "passphrase": { "type": "string", "description": "加密备份口令（仅用于本地加密，不写入日志）" }
        }),
        risk: |act| match act {
            "list_snippets" | "get_settings" | "sync_status" => ToolRisk::SafeRead,
            "delete_snippet" => ToolRisk::Destructive,
            _ => ToolRisk::Write,
        }
    }
}

define_app_tool! {
    /// 领域 10：AI 长期记忆与自定义 Slash 技能管理。
    pub struct AiMemorySkillsTool {
        tool_name: "ai_memory_skills",
        actions: [
            "read_memory", "append_memory", "replace_memory",
            "list_skills", "save_skill", "delete_skill"
        ],
        description: "读写 AI 长期记忆与自定义 Slash 技能：read_memory / append_memory / replace_memory / \
         list_skills / save_skill / delete_skill。",
        schema_props: json!({
            "scope": { "type": "string", "enum": ["global", "host"], "description": "默认 global" },
            "host_id": { "type": "string", "description": "scope=host 时的主机/会话 ID" },
            "content": { "type": "string", "description": "写入的 Markdown 记忆或技能正文" },
            "skill_name": { "type": "string", "description": "Slash 指令名称（如 deploy-check）" },
            "title": { "type": "string" },
            "description": { "type": "string" }
        }),
        risk: |act| match act {
            "read_memory" | "list_skills" => ToolRisk::SafeRead,
            "delete_skill" => ToolRisk::Destructive,
            _ => ToolRisk::Write,
        }
    }
}
