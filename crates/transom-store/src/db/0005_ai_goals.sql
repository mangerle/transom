-- 会话长期目标（Goal）：每个会话最多绑定一个目标，状态与时间线以 JSON 快照持久化。
CREATE TABLE IF NOT EXISTS ai_conversation_goals (
    conversation_id TEXT PRIMARY KEY,
    goal_id         TEXT NOT NULL,
    data_json       TEXT NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ai_conversation_goals_updated
    ON ai_conversation_goals(updated_at_ms);
