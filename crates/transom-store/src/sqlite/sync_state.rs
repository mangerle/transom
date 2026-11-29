//! 同步元数据、增量变更日志（`change_log`）与冲突记录（`sync_conflicts`）的消费仓储。

use rusqlite::params;
use transom_core::AppError;

use crate::db::{DbHandle, SYNC_ENABLED_ENTITY_TYPES, map_sql_err};

/// 默认软删除墓碑与已推送变更日志保留期（30 天，毫秒）。
pub const DEFAULT_TOMBSTONE_RETENTION_MS: i64 = 30 * 24 * 3600 * 1000;

/// 当前云同步目录通道覆盖的实体类型集合（与 [`SYNC_ENABLED_ENTITY_TYPES`] 一致）。
pub const CATALOG_SYNC_ENTITY_TYPES: &[&str] = SYNC_ENABLED_ENTITY_TYPES;

/// 增量日志与过期软删除墓碑垃圾回收报告。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub deleted_change_logs: usize,
    pub purged_tombstones: usize,
}

/// 本机同步元数据快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncMetaRecord {
    pub device_id: String,
    pub local_revision: i64,
    pub last_pushed_seq: i64,
    pub remote_cursor: String,
}

/// 单条增量变更日志记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeLogRecord {
    pub seq: i64,
    pub entity_type: String,
    pub entity_id: String,
    pub op: String,
    pub revision: i64,
    pub payload_hash: String,
    pub created_at_ms: i64,
}

/// 待登记的同步冲突输入。
#[derive(Clone, Debug)]
pub struct SyncConflictInput {
    pub id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub local_revision: i64,
    pub remote_revision: i64,
    pub local_json: String,
    pub remote_json: String,
}

/// 已持久化的同步冲突记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncConflictRecord {
    pub id: String,
    pub entity_type: String,
    pub entity_id: String,
    pub local_revision: i64,
    pub remote_revision: i64,
    pub local_json: String,
    pub remote_json: String,
    pub status: String,
    pub created_at_ms: i64,
}

/// 同步状态、增量日志与冲突管理仓储接口（供 `transom-sync` 消费）。
pub trait SyncStateRepository: Send + Sync {
    /// 读取本机同步元数据（设备 ID、当前修订号、已推送游标）。
    fn meta(&self) -> Result<SyncMetaRecord, AppError>;
    /// 查询序号严格大于 `after_seq` 的增量变更记录（按 `seq` 升序）。
    fn list_changes_since(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<ChangeLogRecord>, AppError>;
    /// 查询序号严格大于 `after_seq` 且属于指定实体类型集合的增量变更记录（按 `seq` 升序）。
    fn list_changes_since_scoped(
        &self,
        after_seq: i64,
        entity_types: &[&str],
        limit: usize,
    ) -> Result<Vec<ChangeLogRecord>, AppError>;
    /// 推进已推送的变更日志序号与远端游标。
    fn advance_pushed_seq(&self, seq: i64, remote_cursor: &str) -> Result<(), AppError>;
    /// 登记一条同步冲突记录。
    fn record_conflict(&self, conflict: SyncConflictInput) -> Result<(), AppError>;
    /// 查询全部待处理（`status = 'pending'`）的同步冲突。
    fn list_pending_conflicts(&self) -> Result<Vec<SyncConflictRecord>, AppError>;
    /// 标记指定冲突已解决（如 `'resolved_local'` / `'resolved_remote'`）。
    fn resolve_conflict(&self, id: &str, resolution: &str) -> Result<(), AppError>;
    /// 按已推送水位线（`seq <= last_pushed_seq`）、时间窗口与同步实体作用域清理过期变更日志和软删除墓碑。
    fn run_gc(&self, retention_ms: i64, entity_types: &[&str]) -> Result<GcReport, AppError>;
}

/// SQLite 实现的同步状态与变更日志消费仓储。
pub struct SqliteSyncStateStore {
    db: DbHandle,
}

impl SqliteSyncStateStore {
    /// 使用共享数据库句柄构造同步状态仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl SyncStateRepository for SqliteSyncStateStore {
    fn meta(&self) -> Result<SyncMetaRecord, AppError> {
        self.db.read(|conn| {
            conn.query_row(
                "SELECT device_id, local_revision, last_pushed_seq, remote_cursor FROM sync_meta WHERE id = 1",
                [],
                |row| {
                    Ok(SyncMetaRecord {
                        device_id: row.get(0)?,
                        local_revision: row.get(1)?,
                        last_pushed_seq: row.get(2)?,
                        remote_cursor: row.get(3)?,
                    })
                },
            )
            .map_err(|e| map_sql_err("读取 sync_meta 同步元数据", e))
        })
    }

    fn list_changes_since(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<ChangeLogRecord>, AppError> {
        self.list_changes_since_scoped(after_seq, &[], limit)
    }

    fn list_changes_since_scoped(
        &self,
        after_seq: i64,
        entity_types: &[&str],
        limit: usize,
    ) -> Result<Vec<ChangeLogRecord>, AppError> {
        self.db.read(|conn| {
            let mut sql = String::from(
                "SELECT seq, entity_type, entity_id, op, revision, payload_hash, created_at_ms
                 FROM change_log
                 WHERE seq > ?1",
            );
            let mut bind_values: Vec<rusqlite::types::Value> = vec![after_seq.into()];
            if !entity_types.is_empty() {
                sql.push_str(" AND entity_type IN (");
                for (idx, ty) in entity_types.iter().enumerate() {
                    if idx > 0 {
                        sql.push_str(", ");
                    }
                    let param_idx = bind_values.len() + 1;
                    sql.push_str(&format!("?{param_idx}"));
                    bind_values.push((*ty).to_owned().into());
                }
                sql.push(')');
            }
            let limit_idx = bind_values.len() + 1;
            sql.push_str(&format!(" ORDER BY seq ASC LIMIT ?{limit_idx}"));
            bind_values.push((limit as i64).into());

            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| map_sql_err("准备查询增量变更日志语句", e))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind_values), |row| {
                    Ok(ChangeLogRecord {
                        seq: row.get(0)?,
                        entity_type: row.get(1)?,
                        entity_id: row.get(2)?,
                        op: row.get(3)?,
                        revision: row.get(4)?,
                        payload_hash: row.get(5)?,
                        created_at_ms: row.get(6)?,
                    })
                })
                .map_err(|e| map_sql_err("查询增量变更日志", e))?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(|e| map_sql_err("读取变更日志行", e))?);
            }
            Ok(out)
        })
    }

    fn advance_pushed_seq(&self, seq: i64, remote_cursor: &str) -> Result<(), AppError> {
        self.db.write(|uow| {
            uow.execute(
                "UPDATE sync_meta SET last_pushed_seq = MAX(last_pushed_seq, ?1), remote_cursor = ?2 WHERE id = 1",
                params![seq, remote_cursor],
            )
            .map_err(|e| map_sql_err("推进已推送同步游标", e))?;
            Ok(())
        })
    }

    fn record_conflict(&self, conflict: SyncConflictInput) -> Result<(), AppError> {
        self.db.write(|uow| {
            uow.execute(
                "INSERT OR REPLACE INTO sync_conflicts
                 (id, entity_type, entity_id, local_revision, remote_revision, local_json, remote_json, status, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8)",
                params![
                    conflict.id,
                    conflict.entity_type,
                    conflict.entity_id,
                    conflict.local_revision,
                    conflict.remote_revision,
                    conflict.local_json,
                    conflict.remote_json,
                    uow.now_ms(),
                ],
            )
            .map_err(|e| map_sql_err("登记同步冲突记录", e))?;
            Ok(())
        })
    }

    fn list_pending_conflicts(&self) -> Result<Vec<SyncConflictRecord>, AppError> {
        self.db.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, entity_type, entity_id, local_revision, remote_revision, local_json, remote_json, status, created_at_ms
                     FROM sync_conflicts
                     WHERE status = 'pending'
                     ORDER BY created_at_ms ASC",
                )
                .map_err(|e| map_sql_err("准备查询待处理冲突语句", e))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(SyncConflictRecord {
                        id: row.get(0)?,
                        entity_type: row.get(1)?,
                        entity_id: row.get(2)?,
                        local_revision: row.get(3)?,
                        remote_revision: row.get(4)?,
                        local_json: row.get(5)?,
                        remote_json: row.get(6)?,
                        status: row.get(7)?,
                        created_at_ms: row.get(8)?,
                    })
                })
                .map_err(|e| map_sql_err("查询待处理冲突", e))?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(|e| map_sql_err("读取冲突记录行", e))?);
            }
            Ok(out)
        })
    }

    fn resolve_conflict(&self, id: &str, resolution: &str) -> Result<(), AppError> {
        self.db.write(|uow| {
            uow.execute(
                "UPDATE sync_conflicts SET status = ?1 WHERE id = ?2",
                params![resolution, id],
            )
            .map_err(|e| map_sql_err("更新同步冲突解决状态", e))?;
            Ok(())
        })
    }

    fn run_gc(&self, retention_ms: i64, entity_types: &[&str]) -> Result<GcReport, AppError> {
        if entity_types.is_empty() {
            return Ok(GcReport::default());
        }
        self.db.write(|uow| {
            let last_pushed_seq: i64 = uow
                .query_row(
                    "SELECT last_pushed_seq FROM sync_meta WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| map_sql_err("读取已推送同步水位线", e))?;
            let cutoff_ms = uow.now_ms().saturating_sub(retention_ms.max(0));

            // 1. 仅清理属于当前同步作用域、已推送到远端且超过保留期的 change_log 记录。
            let mut del_sql =
                String::from("DELETE FROM change_log WHERE seq <= ?1 AND created_at_ms < ?2 AND entity_type IN (");
            let mut bind_values: Vec<rusqlite::types::Value> =
                vec![last_pushed_seq.into(), cutoff_ms.into()];
            for (idx, ty) in entity_types.iter().enumerate() {
                if idx > 0 {
                    del_sql.push_str(", ");
                }
                let param_idx = bind_values.len() + 1;
                del_sql.push_str(&format!("?{param_idx}"));
                bind_values.push((*ty).to_owned().into());
            }
            del_sql.push(')');
            let deleted_active_logs = uow
                .execute(&del_sql, rusqlite::params_from_iter(bind_values))
                .map_err(|e| map_sql_err("清理过期变更日志", e))?;

            // 1.5 回收未启用同步通道的遗留变更日志（超过保留期后清理，避免历史积压）。
            let mut legacy_sql = String::from(
                "DELETE FROM change_log WHERE created_at_ms < ?1 AND entity_type NOT IN (",
            );
            let mut legacy_binds: Vec<rusqlite::types::Value> = vec![cutoff_ms.into()];
            for (idx, ty) in SYNC_ENABLED_ENTITY_TYPES.iter().enumerate() {
                if idx > 0 {
                    legacy_sql.push_str(", ");
                }
                let param_idx = legacy_binds.len() + 1;
                legacy_sql.push_str(&format!("?{param_idx}"));
                legacy_binds.push((*ty).to_owned().into());
            }
            legacy_sql.push(')');
            let deleted_legacy_logs = uow
                .execute(&legacy_sql, rusqlite::params_from_iter(legacy_binds))
                .map_err(|e| map_sql_err("清理未启用同步通道的历史变更日志", e))?;
            let deleted_change_logs = deleted_active_logs.saturating_add(deleted_legacy_logs);

            // 2. 物理清除作用域内对应表的过期软删除墓碑（前提：不存在尚未推送的对应实体变更）。
            let mut purged_tombstones = 0usize;
            for ty in entity_types {
                let Some((table, id_col)) = tombstone_table_for_entity(ty) else {
                    continue;
                };
                let sql = format!(
                    "DELETE FROM {table}
                     WHERE deleted_at_ms IS NOT NULL
                       AND deleted_at_ms < ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM change_log
                           WHERE seq > ?2 AND entity_type = ?3 AND entity_id = {table}.{id_col}
                       )"
                );
                let removed = uow
                    .execute(&sql, params![cutoff_ms, last_pushed_seq, ty])
                    .map_err(|e| map_sql_err("清理过期软删除墓碑", e))?;
                purged_tombstones = purged_tombstones.saturating_add(removed);
            }

            Ok(GcReport {
                deleted_change_logs,
                purged_tombstones,
            })
        })
    }
}

fn tombstone_table_for_entity(entity_type: &str) -> Option<(&'static str, &'static str)> {
    match entity_type {
        "session" => Some(("sessions", "id")),
        "session_folder" => Some(("session_folders", "id")),
        "known_host" => Some(("known_hosts", "host_key")),
        "api_project" => Some(("api_projects", "id")),
        "ai_conversation" => Some(("ai_conversations", "id")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CATALOG_SYNC_ENTITY_TYPES, SqliteSyncStateStore, SyncConflictInput, SyncStateRepository,
    };
    use crate::db::{ChangeOp, DbHandle};

    #[test]
    fn sync_state_consumes_change_log_and_manages_conflicts() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        db.write(|uow| {
            let r1 = uow.next_revision()?;
            uow.record_change("session", "s1", ChangeOp::Upsert, r1, "{}")?;
            let r2 = uow.next_revision()?;
            uow.record_change("session", "s2", ChangeOp::Delete, r2, "")
        })
        .expect("写入测试变更失败");

        let repo = SqliteSyncStateStore::new(db);
        let meta = repo.meta().expect("读取 sync_meta 失败");
        assert_eq!(meta.local_revision, 2);
        assert_eq!(meta.last_pushed_seq, 0);

        let changes = repo.list_changes_since(0, 10).expect("查询变更失败");
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[1].op, "delete");

        repo.advance_pushed_seq(changes[1].seq, "cursor-2")
            .expect("推进游标失败");
        assert!(
            repo.list_changes_since(changes[1].seq, 10)
                .expect("查询空变更失败")
                .is_empty()
        );
        assert_eq!(
            repo.meta().expect("重读 meta 失败").remote_cursor,
            "cursor-2"
        );

        repo.record_conflict(SyncConflictInput {
            id: "c1".into(),
            entity_type: "session".into(),
            entity_id: "s1".into(),
            local_revision: 2,
            remote_revision: 3,
            local_json: "{}".into(),
            remote_json: "{}".into(),
        })
        .expect("登记冲突失败");
        assert_eq!(repo.list_pending_conflicts().expect("查冲突失败").len(), 1);
        repo.resolve_conflict("c1", "resolved_local")
            .expect("解决冲突失败");
        assert!(
            repo.list_pending_conflicts()
                .expect("应无待处理冲突")
                .is_empty()
        );
    }

    #[test]
    fn gc_only_purges_pushed_logs_and_expired_tombstones() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        db.write(|uow| {
            let r1 = uow.next_revision()?;
            uow.execute(
                "INSERT INTO sessions (id, name, protocol, host, port, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                 VALUES ('s-old', 'old', 'ssh', 'h', 22, 0, '{}', ?1, 100, 100)",
                [r1],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;
            uow.execute(
                "INSERT INTO change_log (entity_type, entity_id, op, revision, payload_hash, created_at_ms)
                 VALUES ('session', 's-old', 'delete', ?1, 'h1', 100)",
                [r1],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;

            let r2 = uow.next_revision()?;
            uow.execute(
                "INSERT INTO sessions (id, name, protocol, host, port, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                 VALUES ('s-unpushed', 'unpushed', 'ssh', 'h', 22, 1, '{}', ?1, 100, 100)",
                [r2],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;
            uow.execute(
                "INSERT INTO change_log (entity_type, entity_id, op, revision, payload_hash, created_at_ms)
                 VALUES ('session', 's-unpushed', 'delete', ?1, 'h2', 100)",
                [r2],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;

            // 未接入目录同步的 known_hosts 变更与墓碑不应被目录作用域 GC 误删。
            let r3 = uow.next_revision()?;
            uow.execute(
                "INSERT INTO known_hosts (host_key, host, port, key_type, fingerprint, first_seen_ms, last_seen_ms, revision, updated_at_ms, deleted_at_ms)
                 VALUES ('kh-1', 'example.com', 22, 'ssh-ed25519', 'fp', 100, 100, ?1, 100, 100)",
                [r3],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;
            uow.execute(
                "INSERT INTO change_log (entity_type, entity_id, op, revision, payload_hash, created_at_ms)
                 VALUES ('known_host', 'kh-1', 'delete', ?1, 'h3', 100)",
                [r3],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;
            Ok(())
        })
        .expect("构造测试数据失败");

        let repo = SqliteSyncStateStore::new(db.clone());
        // 仅推进第一条已推送，第二条未推送。
        repo.advance_pushed_seq(1, "c1").expect("推进游标失败");

        let report = repo
            .run_gc(1_000, CATALOG_SYNC_ENTITY_TYPES)
            .expect("执行 GC 失败");
        // 已推送的 s-old 日志 + 过期的未启用同步通道历史 known_host 日志均应被清理；
        // 但 known_hosts 实体墓碑与未推送的 s-unpushed 必须保留。
        assert_eq!(report.deleted_change_logs, 2);
        assert_eq!(report.purged_tombstones, 1);

        // 未推送的 s-unpushed 与未纳入目录作用域的 known_hosts 必须完整保留。
        let (remaining_sessions, remaining_kh): (i64, i64) = db
            .read(|c| {
                let s = c
                    .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
                    .map_err(|e| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            e.to_string(),
                        )
                    })?;
                let k = c
                    .query_row("SELECT COUNT(*) FROM known_hosts", [], |r| r.get(0))
                    .map_err(|e| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            e.to_string(),
                        )
                    })?;
                Ok((s, k))
            })
            .expect("查剩余记录失败");
        assert_eq!(remaining_sessions, 1);
        assert_eq!(remaining_kh, 1);
    }
}
