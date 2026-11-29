//! AI 运维审计日志的 SQLite 持久化（本机日志，不写入 `change_log`）。

use rusqlite::params;
use transom_ai_contracts::{AiAuditEntry, AiError};

use super::AiStore;
use crate::db::map_sql_err;

/// 单条审计记录的最大体积。
const MAX_AUDIT_ENTRY_BYTES: usize = 1024 * 1024;
/// 本地保留的最大审计条数。
const MAX_AUDIT_ROWS: i64 = 20_000;

impl AiStore {
    /// 追加一条 AI 运维审计记录到 `ai_audit_logs` 表，并按上限裁剪最旧记录。
    ///
    /// # Errors
    /// 审计记录超过单条上限或数据库写入失败时返回 [`AiError::StorageFailed`]。
    pub fn append_audit(&self, entry: &AiAuditEntry) -> Result<(), AiError> {
        let line = entry.to_json_line()?;
        if line.len() > MAX_AUDIT_ENTRY_BYTES {
            return Err(AiError::StorageFailed {
                target: "AI 审计记录".to_owned(),
                reason: format!(
                    "单条审计记录超过体积上限（实际 {} 字节，上限 {MAX_AUDIT_ENTRY_BYTES} 字节）",
                    line.len()
                ),
            });
        }
        self.db
            .write(|uow| {
                uow.execute(
                    "INSERT INTO ai_audit_logs (conversation_id, tool_name, summary, ok, duration_ms, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        entry.conversation_id,
                        entry.tool_name,
                        entry.summary,
                        i64::from(entry.ok),
                        entry.duration_ms as i64,
                        uow.now_ms(),
                    ],
                )
                .map_err(|err| map_sql_err("写入 AI 审计日志", err))?;
                uow.execute(
                    "DELETE FROM ai_audit_logs WHERE id NOT IN (
                        SELECT id FROM ai_audit_logs ORDER BY id DESC LIMIT ?1
                     )",
                    [MAX_AUDIT_ROWS],
                )
                .map_err(|err| map_sql_err("裁剪过期 AI 审计日志", err))?;
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_audit_logs".to_owned(),
                reason: err.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use transom_ai_contracts::{AiAuditEntry, ToolRisk};

    use super::AiStore;

    #[test]
    fn appends_audit_entries_to_sqlite() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        for sequence in 0..5 {
            let entry = AiAuditEntry {
                timestamp: format!("2026-11-28T00:00:{sequence:02}Z"),
                conversation_id: "conv-audit".to_owned(),
                host_label: "host-a".to_owned(),
                tool_name: "remote_exec".to_owned(),
                risk: ToolRisk::SafeRead,
                summary: "uptime".to_owned(),
                approved: true,
                ok: true,
                duration_ms: 1,
            };
            store.append_audit(&entry).expect("追加审计失败");
        }
        let count: i64 = store
            .db
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM ai_audit_logs", [], |r| r.get(0))
                    .map_err(|e| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            e.to_string(),
                        )
                    })
            })
            .expect("查询审计计数失败");
        assert_eq!(count, 5);
    }
}
