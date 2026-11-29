//! 基于 SQLite 的命令历史仓储实现。

use rusqlite::params;
use transom_core::{AppError, ErrorCode, HistoryStore};

use crate::db::DbHandle;

/// SQLite 实现的终端命令历史仓储（本机高频数据，不写入 `change_log`）。
pub struct SqliteHistoryStore {
    db: DbHandle,
}

impl SqliteHistoryStore {
    /// 使用共享数据库句柄构造命令历史仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl HistoryStore for SqliteHistoryStore {
    fn load(&self) -> Vec<String> {
        let res: Result<Vec<String>, AppError> = self.db.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT command FROM command_history ORDER BY rowid ASC")
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut out = Vec::new();
            for cmd in rows.flatten() {
                out.push(cmd);
            }
            Ok(out)
        });
        match res {
            Ok(commands) => commands,
            Err(err) => {
                log::warn!("读取 SQLite 命令历史失败，按空表启动: {err}");
                Vec::new()
            }
        }
    }

    fn save(&self, commands: &[String]) -> Result<(), AppError> {
        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            uow.execute("DELETE FROM command_history", [])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut stmt = uow
                .prepare(
                    "INSERT OR REPLACE INTO command_history (id, command, frequency, last_used_ms)
                     VALUES (?1, ?2, 1, ?3)",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            for (idx, cmd) in commands.iter().enumerate() {
                stmt.execute(params![format!("cmd-{idx}"), cmd, now_ms])
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteHistoryStore;
    use crate::db::DbHandle;
    use transom_core::HistoryStore;

    #[test]
    fn sqlite_history_roundtrips_in_order() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteHistoryStore::new(db);
        assert!(store.load().is_empty());
        let cmds = vec!["ls -la".to_owned(), "htop".to_owned()];
        store.save(&cmds).expect("保存命令历史失败");
        assert_eq!(store.load(), cmds);
    }
}
