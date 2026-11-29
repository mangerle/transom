//! 基于 SQLite 的会话目录（`SessionCatalog`）仓储实现，带内存指纹缓存避免全量 diff 开销。

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use transom_core::{
    AppError, Connection, ErrorCode, FolderId, Session, SessionCatalog, SessionFolder, SessionId,
    SessionStore,
};

use crate::db::{ChangeOp, DbHandle, UnitOfWork};

const CATALOG_EXTRAS_KEY: &str = "catalog_extras";

#[derive(Default, Serialize, Deserialize)]
struct CatalogExtras {
    #[serde(default)]
    identities: Vec<transom_core::Identity>,
    #[serde(default)]
    engines: Vec<transom_core::ContainerEngineProfile>,
    #[serde(default)]
    engine_folders: Vec<transom_core::EngineFolder>,
}

#[derive(Clone, PartialEq, Eq)]
struct CatalogFingerprint {
    folders: Vec<(String, u64)>,
    sessions: Vec<(String, u64)>,
    extras_hash: u64,
}

fn hash_json_item<T: Serialize>(item: &T) -> Result<(String, u64), AppError> {
    let json = serde_json::to_string(item)
        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
    let mut hasher = DefaultHasher::new();
    json.hash(&mut hasher);
    Ok((json, hasher.finish()))
}

/// SQLite 实现的会话目录仓储（写入时按实体差异递增 `revision` 并登记 `change_log`）。
pub struct SqliteSessionStore {
    db: DbHandle,
    last_fingerprint: Mutex<Option<CatalogFingerprint>>,
}

impl SqliteSessionStore {
    /// 使用共享数据库句柄构造会话目录仓储。
    pub fn new(db: DbHandle) -> Self {
        Self {
            db,
            last_fingerprint: Mutex::new(None),
        }
    }
}

impl SessionStore for SqliteSessionStore {
    fn load(&self) -> Result<SessionCatalog, AppError> {
        self.db.read(|conn| {
            let mut folders = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT data_json FROM session_folders
                         WHERE deleted_at_ms IS NULL
                         ORDER BY sort_order ASC, rowid ASC",
                    )
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for item in rows {
                    let json = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    let folder: SessionFolder = serde_json::from_str(&json)
                        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                    folders.push(folder);
                }
            }

            let mut sessions = Vec::new();
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT data_json FROM sessions
                         WHERE deleted_at_ms IS NULL
                         ORDER BY sort_order ASC, rowid ASC",
                    )
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for item in rows {
                    let json = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    let session: Session = serde_json::from_str(&json)
                        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                    sessions.push(session);
                }
            }

            let extras_json: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM app_settings WHERE key = ?1",
                    [CATALOG_EXTRAS_KEY],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let extras: CatalogExtras = match extras_json {
                Some(raw) => serde_json::from_str(&raw)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?,
                None => CatalogExtras::default(),
            };

            Ok(SessionCatalog {
                folders,
                sessions,
                identities: extras.identities,
                engines: extras.engines,
                engine_folders: extras.engine_folders,
            })
        })
    }

    fn save(&self, catalog: &SessionCatalog) -> Result<(), AppError> {
        let mut folder_fps = Vec::with_capacity(catalog.folders.len());
        let mut folder_jsons = Vec::with_capacity(catalog.folders.len());
        for folder in &catalog.folders {
            let (json, h) = hash_json_item(folder)?;
            folder_fps.push((folder.id.to_string(), h));
            folder_jsons.push(json);
        }
        let mut session_fps = Vec::with_capacity(catalog.sessions.len());
        let mut session_jsons = Vec::with_capacity(catalog.sessions.len());
        for session in &catalog.sessions {
            let (json, h) = hash_json_item(session)?;
            session_fps.push((session.id.to_string(), h));
            session_jsons.push(json);
        }
        let extras = CatalogExtras {
            identities: catalog.identities.clone(),
            engines: catalog.engines.clone(),
            engine_folders: catalog.engine_folders.clone(),
        };
        let (extras_json, extras_hash) = hash_json_item(&extras)?;
        let fp = CatalogFingerprint {
            folders: folder_fps,
            sessions: session_fps,
            extras_hash,
        };
        if self.last_fingerprint.lock().as_ref() == Some(&fp) {
            return Ok(());
        }

        self.db.write(|uow| {
            save_folders(uow, &catalog.folders, &folder_jsons)?;
            save_sessions(uow, &catalog.sessions, &session_jsons)?;
            save_catalog_extras(uow, &extras_json)
        })?;
        *self.last_fingerprint.lock() = Some(fp);
        Ok(())
    }

    fn upsert_session(&self, session: &Session, sort_order: usize) -> Result<(), AppError> {
        let json = serde_json::to_string(session)
            .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
        let id = session.id.to_string();
        let folder_id = session.folder_id.map(|f| f.to_string());
        let (protocol, host, port) = connection_summary(&session.connection);
        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            let rev = uow.next_revision()?;
            let mut stmt = uow
                .prepare_cached(
                    "INSERT INTO sessions
                     (id, folder_id, name, protocol, host, port, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)
                     ON CONFLICT(id) DO UPDATE SET
                       folder_id = excluded.folder_id,
                       name = excluded.name,
                       protocol = excluded.protocol,
                       host = excluded.host,
                       port = excluded.port,
                       sort_order = excluded.sort_order,
                       data_json = excluded.data_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms,
                       deleted_at_ms = NULL",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            stmt.execute(params![
                id,
                folder_id,
                session.name,
                protocol,
                host,
                i64::from(port),
                sort_order as i64,
                json,
                rev,
                now_ms
            ])
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session", &id, ChangeOp::Upsert, rev, &json)
        })?;
        *self.last_fingerprint.lock() = None;
        Ok(())
    }

    fn delete_session(&self, id: SessionId) -> Result<(), AppError> {
        let id_str = id.to_string();
        soft_delete_catalog_entity(&self.db, "sessions", "session", &id_str)?;
        *self.last_fingerprint.lock() = None;
        Ok(())
    }

    fn upsert_folder(&self, folder: &SessionFolder, sort_order: usize) -> Result<(), AppError> {
        let json = serde_json::to_string(folder)
            .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
        let id = folder.id.to_string();
        let parent_id = folder.parent.map(|p| p.to_string());
        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            let rev = uow.next_revision()?;
            let mut stmt = uow
                .prepare_cached(
                    "INSERT INTO session_folders
                     (id, parent_id, name, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
                     ON CONFLICT(id) DO UPDATE SET
                       parent_id = excluded.parent_id,
                       name = excluded.name,
                       sort_order = excluded.sort_order,
                       data_json = excluded.data_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms,
                       deleted_at_ms = NULL",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            stmt.execute(params![id, parent_id, folder.name, sort_order as i64, json, rev, now_ms])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session_folder", &id, ChangeOp::Upsert, rev, &json)
        })?;
        *self.last_fingerprint.lock() = None;
        Ok(())
    }

    fn delete_folder(&self, id: FolderId) -> Result<(), AppError> {
        let id_str = id.to_string();
        soft_delete_catalog_entity(&self.db, "session_folders", "session_folder", &id_str)?;
        *self.last_fingerprint.lock() = None;
        Ok(())
    }
}

fn soft_delete_catalog_entity(
    db: &DbHandle,
    table: &str,
    entity_type: &str,
    id: &str,
) -> Result<(), AppError> {
    db.write(|uow| {
        let now_ms = uow.now_ms();
        let rev = uow.next_revision()?;
        let sql = format!(
            "UPDATE {table} SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2
             WHERE id = ?3 AND deleted_at_ms IS NULL"
        );
        let changed = uow
            .execute(&sql, params![now_ms, rev, id])
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        if changed > 0 {
            uow.record_change(entity_type, id, ChangeOp::Delete, rev, "")?;
        }
        Ok(())
    })
}

fn save_folders(
    uow: &UnitOfWork<'_>,
    folders: &[SessionFolder],
    jsons: &[String],
) -> Result<(), AppError> {
    let now_ms = uow.now_ms();
    let existing = load_active_map(uow, "session_folders")?;
    let mut active_ids = HashSet::with_capacity(folders.len());

    {
        let mut upsert_stmt = uow
            .prepare_cached(
                "INSERT INTO session_folders
                 (id, parent_id, name, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)
                 ON CONFLICT(id) DO UPDATE SET
                   parent_id = excluded.parent_id,
                   name = excluded.name,
                   sort_order = excluded.sort_order,
                   data_json = excluded.data_json,
                   revision = excluded.revision,
                   updated_at_ms = excluded.updated_at_ms,
                   deleted_at_ms = NULL",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for (idx, (folder, json)) in folders.iter().zip(jsons.iter()).enumerate() {
            let id = folder.id.to_string();
            active_ids.insert(id.clone());
            if existing.get(&id).is_some_and(|(old_json, old_order)| {
                old_json == json && *old_order == idx as i64
            }) {
                continue;
            }
            let rev = uow.next_revision()?;
            let parent_id = folder.parent.map(|p| p.to_string());
            upsert_stmt
                .execute(params![id, parent_id, folder.name, idx as i64, json, rev, now_ms])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session_folder", &id, ChangeOp::Upsert, rev, json)?;
        }
    }

    {
        let mut delete_stmt = uow
            .prepare_cached(
                "UPDATE session_folders SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2 WHERE id = ?3",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for deleted_id in existing.keys().filter(|id| !active_ids.contains(*id)) {
            let rev = uow.next_revision()?;
            delete_stmt
                .execute(params![now_ms, rev, deleted_id])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session_folder", deleted_id, ChangeOp::Delete, rev, "")?;
        }
    }
    Ok(())
}

fn save_sessions(
    uow: &UnitOfWork<'_>,
    sessions: &[Session],
    jsons: &[String],
) -> Result<(), AppError> {
    let now_ms = uow.now_ms();
    let existing = load_active_map(uow, "sessions")?;
    let mut active_ids = HashSet::with_capacity(sessions.len());

    {
        let mut upsert_stmt = uow
            .prepare_cached(
                "INSERT INTO sessions
                 (id, folder_id, name, protocol, host, port, sort_order, data_json, revision, updated_at_ms, deleted_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)
                 ON CONFLICT(id) DO UPDATE SET
                   folder_id = excluded.folder_id,
                   name = excluded.name,
                   protocol = excluded.protocol,
                   host = excluded.host,
                   port = excluded.port,
                   sort_order = excluded.sort_order,
                   data_json = excluded.data_json,
                   revision = excluded.revision,
                   updated_at_ms = excluded.updated_at_ms,
                   deleted_at_ms = NULL",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for (idx, (session, json)) in sessions.iter().zip(jsons.iter()).enumerate() {
            let id = session.id.to_string();
            active_ids.insert(id.clone());
            if existing.get(&id).is_some_and(|(old_json, old_order)| {
                old_json == json && *old_order == idx as i64
            }) {
                continue;
            }
            let rev = uow.next_revision()?;
            let folder_id = session.folder_id.map(|f| f.to_string());
            let (protocol, host, port) = connection_summary(&session.connection);
            upsert_stmt
                .execute(params![
                    id,
                    folder_id,
                    session.name,
                    protocol,
                    host,
                    i64::from(port),
                    idx as i64,
                    json,
                    rev,
                    now_ms
                ])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session", &id, ChangeOp::Upsert, rev, json)?;
        }
    }

    {
        let mut delete_stmt = uow
            .prepare_cached(
                "UPDATE sessions SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2 WHERE id = ?3",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for deleted_id in existing.keys().filter(|id| !active_ids.contains(*id)) {
            let rev = uow.next_revision()?;
            delete_stmt
                .execute(params![now_ms, rev, deleted_id])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            uow.record_change("session", deleted_id, ChangeOp::Delete, rev, "")?;
        }
    }
    Ok(())
}

fn save_catalog_extras(uow: &UnitOfWork<'_>, json: &str) -> Result<(), AppError> {
    let existing: Option<String> = uow
        .query_row(
            "SELECT value_json FROM app_settings WHERE key = ?1",
            [CATALOG_EXTRAS_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    if existing.as_deref() == Some(json) {
        return Ok(());
    }
    let rev = uow.next_revision()?;
    uow.execute(
        "INSERT INTO app_settings (key, value_json, revision, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(key) DO UPDATE SET
           value_json = excluded.value_json,
           revision = excluded.revision,
           updated_at_ms = excluded.updated_at_ms",
        params![CATALOG_EXTRAS_KEY, json, rev, uow.now_ms()],
    )
    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    uow.record_change("catalog_extras", CATALOG_EXTRAS_KEY, ChangeOp::Upsert, rev, json)
}

fn load_active_map(
    uow: &UnitOfWork<'_>,
    table: &str,
) -> Result<HashMap<String, (String, i64)>, AppError> {
    let sql = format!(
        "SELECT id, data_json, sort_order FROM {table} WHERE deleted_at_ms IS NULL"
    );
    let mut stmt = uow
        .prepare(&sql)
        .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    let mut map = HashMap::new();
    for item in rows {
        let (id, json, order) = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        map.insert(id, (json, order));
    }
    Ok(map)
}

fn connection_summary(conn: &Connection) -> (&'static str, String, u16) {
    match conn {
        Connection::Ssh(c) => ("ssh", c.host.clone(), c.port),
        Connection::Local(_) => ("local", "localhost".to_owned(), 0),
        Connection::Serial(c) => ("serial", c.port.clone(), 0),
        Connection::Telnet(c) => ("telnet", c.host.clone(), c.port),
        Connection::Mosh(c) => ("mosh", c.host.clone(), c.ssh_port),
        Connection::Ftp(c) => ("ftp", c.host.clone(), c.port),
        Connection::ContainerEngine(c) => ("container", c.display_name(), 0),
        Connection::Rdp(c) => ("rdp", c.host.clone(), c.port),
        _ => ("other", String::new(), 0),
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteSessionStore;
    use crate::db::DbHandle;
    use transom_core::{
        Connection, Session, SessionCatalog, SessionFolder, SessionStore, SshConnection,
    };

    #[test]
    fn sqlite_session_store_roundtrips_and_skips_unchanged_saves() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let sessions = SqliteSessionStore::new(db.clone());

        let folder = SessionFolder::new("Prod", None);
        let session = Session::new(
            "web-1",
            Connection::Ssh(SshConnection::new("10.0.0.1", "root")),
        );
        let catalog = SessionCatalog {
            folders: vec![folder],
            sessions: vec![session],
            ..SessionCatalog::default()
        };
        sessions.save(&catalog).expect("保存会话目录失败");
        // 第二次保存完全相同的快照应命中内存指纹缓存，不产生冗余写入。
        sessions.save(&catalog).expect("幂等保存失败");

        let loaded = sessions.load().expect("读取会话目录失败");
        assert_eq!(loaded.folders.len(), 1);
        assert_eq!(loaded.sessions.len(), 1);

        let rev_before_noop: i64 = db
            .read(|c| {
                c.query_row("SELECT local_revision FROM sync_meta WHERE id = 1", [], |r| r.get(0))
                    .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
            })
            .expect("读取 revision 失败");
        assert_eq!(rev_before_noop, 3);

        // 删除会话后应写入 delete 墓碑并登记 change_log。
        let empty = SessionCatalog::default();
        sessions.save(&empty).expect("清空会话目录失败");
        assert!(sessions.load().expect("读取空目录失败").sessions.is_empty());
    }

    #[test]
    fn incremental_session_and_folder_ops_bypass_full_catalog_save() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteSessionStore::new(db.clone());

        let folder = SessionFolder::new("Ops", None);
        let mut session = Session::new(
            "db-1",
            Connection::Ssh(SshConnection::new("10.0.0.2", "ubuntu")),
        );
        session.folder_id = Some(folder.id);

        store.upsert_folder(&folder, 0).expect("增量插入文件夹失败");
        store.upsert_session(&session, 0).expect("增量插入会话失败");

        let loaded = store.load().expect("读取目录失败");
        assert_eq!(loaded.folders.len(), 1);
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].name, "db-1");

        store.delete_session(session.id).expect("增量删除会话失败");
        store.delete_folder(folder.id).expect("增量删除文件夹失败");

        let after_del = store.load().expect("删除后读取目录失败");
        assert!(after_del.folders.is_empty());
        assert!(after_del.sessions.is_empty());

        let log_count: i64 = db
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
                    .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
            })
            .expect("查询 change_log 失败");
        assert_eq!(log_count, 4);
    }
}
