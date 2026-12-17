-- 19. AI 运行期有序事件日志与检查点（异常退出后恢复半截输出，不参与同步）
CREATE TABLE IF NOT EXISTS ai_run_journals (
    run_id          TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    checkpoint_json TEXT NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_run_journals_conversation
    ON ai_run_journals (conversation_id);
