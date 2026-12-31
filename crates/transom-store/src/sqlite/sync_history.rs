//! 基于 SQLite 的云同步历史仓储实现。

use rusqlite::params;
use transom_core::AppError;

use crate::db::{DbHandle, map_sql_err};
use crate::{MAX_SYNC_HISTORY_ENTRIES, SyncHistoryEntry, SyncHistoryRepository, SyncHistoryStatus};

/// SQLite 实现的云同步历史仓储（本机活动日志，不写入 `change_log`）。
pub struct SqliteSyncHistoryStore {
    db: DbHandle,
}

impl SqliteSyncHistoryStore {
    /// 使用共享数据库句柄构造同步历史仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl SyncHistoryRepository for SqliteSyncHistoryStore {
    fn load(&self) -> Vec<SyncHistoryEntry> {
        let res: Result<Vec<SyncHistoryEntry>, AppError> = self.db.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, at_ms, operation, trigger, status, provider, duration_ms, sessions, folders, bytes, message
                     FROM sync_history
                     ORDER BY at_ms DESC
                     LIMIT ?1",
                )
                .map_err(|e| map_sql_err("准备查询云同步历史语句", e))?;
            let rows = stmt
                .query_map([MAX_SYNC_HISTORY_ENTRIES as i64], |row| {
                    let op_json: String = row.get(2)?;
                    let trigger_json: String = row.get(3)?;
                    let status_json: String = row.get(4)?;
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        op_json,
                        trigger_json,
                        status_json,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, String>(10)?,
                    ))
                })
                .map_err(|e| map_sql_err("查询云同步历史", e))?;

            let mut out = Vec::with_capacity(64);
            for item in rows.flatten() {
                let Ok(operation) = serde_json::from_str(&item.2) else {
                    continue;
                };
                let Ok(trigger) = serde_json::from_str(&item.3) else {
                    continue;
                };
                let status: SyncHistoryStatus =
                    serde_json::from_str(&item.4).unwrap_or(SyncHistoryStatus::Idle);
                out.push(SyncHistoryEntry {
                    id: item.0,
                    at_ms: item.1,
                    operation,
                    trigger,
                    status,
                    provider: item.5,
                    duration_ms: item.6.max(0) as u64,
                    sessions: item.7.max(0) as usize,
                    folders: item.8.max(0) as usize,
                    bytes: item.9.max(0) as u64,
                    message: item.10,
                });
            }
            Ok(out)
        });
        match res {
            Ok(entries) => entries,
            Err(err) => {
                log::warn!("从 SQLite 读取云同步历史失败: {err}");
                Vec::new()
            }
        }
    }

    fn append(&self, entry: SyncHistoryEntry) {
        let res = self.db.write(|uow| {
            let op_json = serde_json::to_string(&entry.operation).unwrap_or_default();
            let trigger_json = serde_json::to_string(&entry.trigger).unwrap_or_default();
            let status_json = serde_json::to_string(&entry.status).unwrap_or_default();
            uow.execute(
                "INSERT OR REPLACE INTO sync_history
                 (id, at_ms, operation, trigger, status, provider, duration_ms, sessions, folders, bytes, message)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    entry.id,
                    entry.at_ms,
                    op_json,
                    trigger_json,
                    status_json,
                    entry.provider,
                    entry.duration_ms as i64,
                    entry.sessions as i64,
                    entry.folders as i64,
                    entry.bytes as i64,
                    entry.message,
                ],
            )
            .map_err(|e| map_sql_err("写入云同步历史", e))?;
            // 仅保留最近 MAX_SYNC_HISTORY_ENTRIES 条，避免无限膨胀。
            uow.execute(
                "DELETE FROM sync_history WHERE id NOT IN (
                    SELECT id FROM sync_history ORDER BY at_ms DESC LIMIT ?1
                 )",
                [MAX_SYNC_HISTORY_ENTRIES as i64],
            )
            .map_err(|e| map_sql_err("裁剪过期云同步历史", e))?;
            Ok(())
        });
        if let Err(err) = res {
            log::warn!("写入云同步历史到 SQLite 失败: {err}");
        }
    }

    fn clear(&self) {
        if let Err(err) = self.db.write(|uow| {
            uow.execute("DELETE FROM sync_history", [])
                .map_err(|e| map_sql_err("清空云同步历史", e))?;
            Ok(())
        }) {
            log::warn!("清空 SQLite 云同步历史失败: {err}");
        }
    }

    fn shutdown(&self) {
        // 同步写入，无需额外后台线程收尾；WAL checkpoint 由 DbHandle::shutdown 统一负责。
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteSyncHistoryStore;
    use crate::db::DbHandle;
    use crate::{
        MAX_SYNC_HISTORY_ENTRIES, SyncHistoryEntry, SyncHistoryRepository, SyncHistoryStatus,
    };
    use transom_core::{SyncOperation, SyncTrigger};

    #[test]
    fn sqlite_sync_history_orders_and_caps_entries() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteSyncHistoryStore::new(db);
        for i in 0..(MAX_SYNC_HISTORY_ENTRIES + 5) {
            store.append(SyncHistoryEntry {
                id: format!("id-{i}"),
                at_ms: i as i64,
                operation: SyncOperation::Check,
                trigger: SyncTrigger::Periodic,
                status: SyncHistoryStatus::Success,
                provider: "webdav".into(),
                duration_ms: 10,
                sessions: 1,
                folders: 0,
                bytes: 64,
                message: "ok".into(),
            });
        }
        let loaded = store.load();
        assert_eq!(loaded.len(), MAX_SYNC_HISTORY_ENTRIES);
        assert_eq!(loaded[0].at_ms, (MAX_SYNC_HISTORY_ENTRIES + 4) as i64);

        store.clear();
        assert!(store.load().is_empty());
    }
}
