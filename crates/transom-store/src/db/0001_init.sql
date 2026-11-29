-- Transom 本地持久化全量初始化表结构（版本 1）
-- 规范：
-- 1. 参与跨设备同步的表统一包含 revision / updated_at_ms / deleted_at_ms（软删除墓碑）；
-- 2. 所有同步表的写入必须通过 UnitOfWork 在同一事务内递增 sync_meta.local_revision 并写入 change_log；
-- 3. 本机专属表（git_projects / command_history / sync_history / ai_audit_logs / ai_usage_totals / ai_checkpoints）不写 change_log。

-- 1. 数据库迁移版本表
CREATE TABLE IF NOT EXISTS schema_migrations (
    version       INTEGER PRIMARY KEY,
    applied_at_ms INTEGER NOT NULL
);

-- 2. 本机同步元数据（单行 id = 1）
CREATE TABLE IF NOT EXISTS sync_meta (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    device_id       TEXT NOT NULL,
    local_revision  INTEGER NOT NULL DEFAULT 0,
    last_pushed_seq INTEGER NOT NULL DEFAULT 0,
    remote_cursor   TEXT NOT NULL DEFAULT ''
);

-- 3. 增量同步变更日志
CREATE TABLE IF NOT EXISTS change_log (
    seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type   TEXT NOT NULL,
    entity_id     TEXT NOT NULL,
    op            TEXT NOT NULL CHECK (op IN ('upsert', 'delete')),
    revision      INTEGER NOT NULL,
    payload_hash  TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_change_log_entity ON change_log (entity_type, entity_id, seq);

-- 4. 同步冲突暂存表
CREATE TABLE IF NOT EXISTS sync_conflicts (
    id             TEXT PRIMARY KEY,
    entity_type    TEXT NOT NULL,
    entity_id      TEXT NOT NULL,
    local_revision INTEGER NOT NULL,
    remote_revision INTEGER NOT NULL,
    local_json     TEXT NOT NULL,
    remote_json    TEXT NOT NULL,
    status         TEXT NOT NULL DEFAULT 'pending',
    created_at_ms  INTEGER NOT NULL
);

-- 5. 云同步活动历史（本机日志，不同步）
CREATE TABLE IF NOT EXISTS sync_history (
    id          TEXT PRIMARY KEY,
    at_ms       INTEGER NOT NULL,
    operation   TEXT NOT NULL,
    trigger     TEXT NOT NULL,
    status      TEXT NOT NULL,
    provider    TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    sessions    INTEGER NOT NULL,
    folders     INTEGER NOT NULL,
    bytes       INTEGER NOT NULL,
    message     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sync_history_at ON sync_history (at_ms DESC);

-- 6. 应用设置（按模块键存储，支持增量同步）
CREATE TABLE IF NOT EXISTS app_settings (
    key           TEXT PRIMARY KEY,
    value_json    TEXT NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

-- 7. 会话目录文件夹
CREATE TABLE IF NOT EXISTS session_folders (
    id            TEXT PRIMARY KEY,
    parent_id     TEXT,
    name          TEXT NOT NULL,
    sort_order    INTEGER NOT NULL DEFAULT 0,
    data_json     TEXT NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_session_folders_parent ON session_folders (parent_id, sort_order);

-- 8. 会话连接条目
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,
    folder_id     TEXT,
    name          TEXT NOT NULL,
    protocol      TEXT NOT NULL,
    host          TEXT NOT NULL,
    port          INTEGER NOT NULL DEFAULT 22,
    sort_order    INTEGER NOT NULL DEFAULT 0,
    data_json     TEXT NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_sessions_folder ON sessions (folder_id, sort_order);

-- 9. 已知主机公钥指纹
CREATE TABLE IF NOT EXISTS known_hosts (
    host_key      TEXT PRIMARY KEY,
    host          TEXT NOT NULL,
    port          INTEGER NOT NULL,
    key_type      TEXT NOT NULL,
    fingerprint   TEXT NOT NULL,
    public_key    TEXT,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms  INTEGER NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);

-- 10. API 客户端项目
CREATE TABLE IF NOT EXISTS api_projects (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    data_json     TEXT NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    deleted_at_ms INTEGER
);

-- 11. 本机 Git 项目列表（本机绝对路径，不同步）
CREATE TABLE IF NOT EXISTS git_projects (
    id            TEXT PRIMARY KEY,
    path          TEXT NOT NULL UNIQUE,
    name          TEXT NOT NULL,
    data_json     TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

-- 12. 终端命令历史（本机高频，不同步）
CREATE TABLE IF NOT EXISTS command_history (
    id           TEXT PRIMARY KEY,
    command      TEXT NOT NULL UNIQUE,
    frequency    INTEGER NOT NULL DEFAULT 1,
    last_used_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_command_history_freq ON command_history (frequency DESC, last_used_ms DESC);

-- 13. AI 供应商与模型设置
CREATE TABLE IF NOT EXISTS ai_settings (
    id            TEXT PRIMARY KEY,
    data_json     TEXT NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

-- 14. AI 对话索引
CREATE TABLE IF NOT EXISTS ai_conversations (
    id            TEXT PRIMARY KEY,
    title         TEXT NOT NULL,
    host_id       TEXT,
    pinned        INTEGER NOT NULL DEFAULT 0,
    archived      INTEGER NOT NULL DEFAULT 0,
    data_json     TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    revision      INTEGER NOT NULL DEFAULT 0,
    deleted_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_ai_conversations_updated ON ai_conversations (pinned DESC, updated_at_ms DESC);

-- 15. AI 对话树状消息条目
CREATE TABLE IF NOT EXISTS ai_conversation_entries (
    id              TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    parent_id       TEXT,
    seq             INTEGER NOT NULL,
    kind            TEXT NOT NULL,
    payload_json    TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_entries_conv_seq ON ai_conversation_entries (conversation_id, seq);

-- 16. AI Token 用量统计（单行 id = 1，不同步）
CREATE TABLE IF NOT EXISTS ai_usage_totals (
    id            INTEGER PRIMARY KEY CHECK (id = 1),
    day_key       TEXT NOT NULL,
    today_tokens  INTEGER NOT NULL DEFAULT 0,
    month_key     TEXT NOT NULL,
    month_tokens  INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL
);

-- 17. AI 检查点清单（绑定本机 blobs，不同步）
CREATE TABLE IF NOT EXISTS ai_checkpoints (
    conversation_id TEXT PRIMARY KEY,
    manifest_json   TEXT NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);

-- 18. AI 工具调用审计日志（本机日志，不同步）
CREATE TABLE IF NOT EXISTS ai_audit_logs (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id TEXT,
    tool_name       TEXT NOT NULL,
    summary         TEXT NOT NULL,
    ok              INTEGER NOT NULL,
    duration_ms     INTEGER NOT NULL,
    created_at_ms   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ai_audit_created ON ai_audit_logs (created_at_ms DESC);
