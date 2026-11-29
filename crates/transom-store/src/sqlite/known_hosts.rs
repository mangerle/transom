//! 基于 SQLite 的已知主机指纹（TOFU）仓储实现。

use rusqlite::{OptionalExtension, params};
use transom_core::{
    AppError, HostKeyInfo, HostKeyRecord, HostKeyStatus, KnownHostsStore, normalize_host,
};

use super::sync_helpers::ser_err;
use crate::db::{ChangeOp, DbHandle, map_sql_err};

/// SQLite 实现的已知主机公钥仓储（参与跨设备同步，写入 `change_log` 与软删除墓碑）。
pub struct SqliteKnownHostsStore {
    db: DbHandle,
}

impl SqliteKnownHostsStore {
    /// 使用共享数据库句柄构造已知主机仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

fn host_key(host: &str, port: u16) -> String {
    format!("{}:{}", normalize_host(host), port)
}

impl KnownHostsStore for SqliteKnownHostsStore {
    fn check(&self, host: &str, port: u16, info: &HostKeyInfo) -> Result<HostKeyStatus, AppError> {
        let key = host_key(host, port);
        self.db.read(|conn| {
            let existing: Option<String> = conn
                .query_row(
                    "SELECT fingerprint FROM known_hosts WHERE host_key = ?1 AND deleted_at_ms IS NULL",
                    [key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| map_sql_err("检查已知主机指纹", e))?;
            match existing {
                None => Ok(HostKeyStatus::Unknown),
                Some(fp) if fp == info.fingerprint => Ok(HostKeyStatus::Match),
                Some(previous_fingerprint) => Ok(HostKeyStatus::Mismatch {
                    previous_fingerprint,
                }),
            }
        })
    }

    fn record(&self, host: &str, port: u16, info: &HostKeyInfo) -> Result<(), AppError> {
        let norm_host = normalize_host(host);
        let key = format!("{norm_host}:{port}");
        self.db.write(|uow| {
            let rev = uow.next_revision()?;
            let now_ms = uow.now_ms();
            let first_seen: Option<i64> = uow
                .query_row(
                    "SELECT first_seen_ms FROM known_hosts WHERE host_key = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| map_sql_err("检查已知主机指纹", e))?;
            let first_seen_ms = first_seen.unwrap_or(now_ms);
            uow.execute(
                "INSERT INTO known_hosts
                 (host_key, host, port, key_type, fingerprint, public_key, first_seen_ms, last_seen_ms, revision, updated_at_ms, deleted_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?8, NULL)
                 ON CONFLICT(host_key) DO UPDATE SET
                   host = excluded.host,
                   port = excluded.port,
                   key_type = excluded.key_type,
                   fingerprint = excluded.fingerprint,
                   public_key = excluded.public_key,
                   last_seen_ms = excluded.last_seen_ms,
                   revision = excluded.revision,
                   updated_at_ms = excluded.updated_at_ms,
                   deleted_at_ms = NULL",
                params![
                    key,
                    norm_host,
                    i64::from(port),
                    info.algorithm,
                    info.fingerprint,
                    info.public_key,
                    first_seen_ms,
                    now_ms,
                    rev,
                ],
            )
            .map_err(|e| map_sql_err("写入已知主机指纹", e))?;
            let payload = serde_json::to_string(info).map_err(|e| ser_err("序列化主机密钥", e))?;
            uow.record_change("known_host", &key, ChangeOp::Upsert, rev, &payload)
        })
    }

    fn remove(&self, host: &str, port: u16) -> Result<(), AppError> {
        let key = host_key(host, port);
        self.db.write(|uow| {
            let rev = uow.next_revision()?;
            let now_ms = uow.now_ms();
            let changed = uow
                .execute(
                    "UPDATE known_hosts SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2
                     WHERE host_key = ?3 AND deleted_at_ms IS NULL",
                    params![now_ms, rev, key],
                )
                .map_err(|e| map_sql_err("软删除已知主机", e))?;
            if changed > 0 {
                uow.record_change("known_host", &key, ChangeOp::Delete, rev, "")?;
            }
            Ok(())
        })
    }

    fn list(&self) -> Result<Vec<HostKeyRecord>, AppError> {
        self.db.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT host, port, key_type, fingerprint, public_key
                     FROM known_hosts
                     WHERE deleted_at_ms IS NULL
                     ORDER BY host ASC, port ASC",
                )
                .map_err(|e| map_sql_err("准备查询已知主机语句", e))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(HostKeyRecord {
                        host: row.get(0)?,
                        port: row.get::<_, i64>(1)? as u16,
                        algorithm: row.get(2)?,
                        fingerprint: row.get(3)?,
                        public_key: row.get(4)?,
                    })
                })
                .map_err(|e| map_sql_err("查询已知主机列表", e))?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(|e| map_sql_err("读取已知主机行", e))?);
            }
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteKnownHostsStore;
    use crate::db::DbHandle;
    use transom_core::{HostKeyInfo, HostKeyStatus, KnownHostsStore};

    #[test]
    fn sqlite_known_hosts_records_checks_and_soft_deletes() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteKnownHostsStore::new(db.clone());
        let info = HostKeyInfo::new("ssh-ed25519", "SHA256:abc", None);

        assert_eq!(
            store.check("Example.com", 22, &info).expect("检查失败"),
            HostKeyStatus::Unknown
        );
        store.record("Example.com", 22, &info).expect("记录失败");
        assert_eq!(
            store.check("example.com", 22, &info).expect("检查失败"),
            HostKeyStatus::Match
        );
        assert_eq!(store.list().expect("列表失败").len(), 1);

        store.remove("example.com", 22).expect("删除失败");
        assert!(store.list().expect("列表失败").is_empty());
        let (rev, has_tombstone, log_count): (i64, bool, i64) = db
            .read(|c| {
                let (r, del): (i64, Option<i64>) = c
                    .query_row(
                        "SELECT revision, deleted_at_ms FROM known_hosts WHERE host_key = 'example.com:22'",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .map_err(|e| crate::db::map_sql_err("查询已知主机墓碑", e))?;
                let logs: i64 = c
                    .query_row("SELECT COUNT(*) FROM change_log", [], |row| row.get(0))
                    .map_err(|e| crate::db::map_sql_err("查询 change_log", e))?;
                Ok((r, del.is_some(), logs))
            })
            .expect("查询状态失败");
        assert_eq!(rev, 2);
        assert!(has_tombstone);
        assert_eq!(log_count, 0);
    }
}
