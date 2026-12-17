-- 18. AI 对话阅读位置与卡片展开状态（本机 UI 状态，不参与同步）
CREATE TABLE IF NOT EXISTS ai_conversation_view_states (
    conversation_id TEXT PRIMARY KEY,
    state_json      TEXT NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);
