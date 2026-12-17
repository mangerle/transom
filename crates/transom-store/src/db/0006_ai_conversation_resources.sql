-- 会话级资源允许范围（技能/工具/MCP Server/面板扩展能力白名单）。
CREATE TABLE IF NOT EXISTS ai_conversation_resource_scopes (
    conversation_id TEXT PRIMARY KEY,
    data_json       TEXT NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);
