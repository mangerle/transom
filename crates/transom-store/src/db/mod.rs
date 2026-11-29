//! SQLite 统一数据库句柄：单写连接 + 只读连接池 + WAL 生命周期管理。
//!
//! 设计原理（Why）：
//! - 桌面端并发以“高频界面读取 + 低频用户配置/会话写入”为主；
//! - 单写连接通过 `Mutex<Connection>` 串行化，彻底消除 `SQLITE_BUSY` 写锁竞争；
//! - 只读查询复用只读连接池（`READ_ONLY` + `query_only = ON`），在 WAL 模式下与写事务完全并发。

mod migrations;
mod uow;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use transom_core::{AppError, ErrorCode};

pub(crate) use self::migrations::map_sql_err;
use self::migrations::run_migrations;
pub use self::uow::{ChangeOp, SYNC_ENABLED_ENTITY_TYPES, UnitOfWork};

const MAX_READ_POOL_SIZE: usize = 4;

/// 数据库连接池与生命周期句柄（内部使用 `Arc` 共享，支持轻量克隆）。
#[derive(Clone)]
pub struct DbHandle {
    inner: Arc<DbInner>,
}

enum DbState {
    Ready {
        db_path: Option<PathBuf>,
        writer: Mutex<Connection>,
        readers: Mutex<Vec<Connection>>,
    },
    Broken(String),
}

struct DbInner {
    state: DbState,
}

impl DbHandle {
    /// 打开指定路径的 SQLite 数据库（自动创建父目录、启用 WAL 并执行迁移）。
    ///
    /// # Errors
    /// 目录创建失败、数据库连接失败或迁移失败时返回 [`AppError`]。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, AppError> {
        let db_path = path.into();
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                AppError::with_detail(
                    ErrorCode::Io,
                    format!("创建数据库目录失败（{}）: {err}", parent.display()),
                )
            })?;
        }

        let mut writer = Connection::open(&db_path)
            .map_err(|err| map_sql_err(&format!("打开数据库（{}）", db_path.display()), err))?;
        configure_writer(&writer)?;
        run_migrations(&mut writer)?;

        Ok(Self {
            inner: Arc::new(DbInner {
                state: DbState::Ready {
                    db_path: Some(db_path),
                    writer: Mutex::new(writer),
                    readers: Mutex::new(Vec::with_capacity(MAX_READ_POOL_SIZE)),
                },
            }),
        })
    }

    /// 构造一个永久失败的数据库句柄（用于路径非法时拒绝静默降级）。
    pub(crate) fn broken(reason: String) -> Self {
        Self {
            inner: Arc::new(DbInner {
                state: DbState::Broken(reason),
            }),
        }
    }

    /// 打开纯内存数据库（专供单元测试使用；所有读写均在同一连接上串行执行）。
    ///
    /// # Errors
    /// 内存库初始化或迁移失败时返回 [`AppError`]。
    pub fn open_in_memory() -> Result<Self, AppError> {
        let mut writer =
            Connection::open_in_memory().map_err(|err| map_sql_err("打开内存数据库", err))?;
        writer
            .execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|err| map_sql_err("配置内存数据库外键", err))?;
        run_migrations(&mut writer)?;

        Ok(Self {
            inner: Arc::new(DbInner {
                state: DbState::Ready {
                    db_path: None,
                    writer: Mutex::new(writer),
                    readers: Mutex::new(Vec::new()),
                },
            }),
        })
    }

    /// 执行只读查询（在 WAL 模式下与写操作并发，不阻塞写锁）。
    ///
    /// # Errors
    /// 打开只读连接或查询闭包返回错误时向上传播 [`AppError`]。
    pub fn read<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&Connection) -> Result<R, AppError>,
    {
        match &self.inner.state {
            DbState::Broken(reason) => Err(AppError::with_detail(ErrorCode::Io, reason.clone())),
            DbState::Ready {
                db_path: None,
                writer,
                ..
            } => {
                let guard = writer.lock();
                f(&guard)
            }
            DbState::Ready {
                db_path: Some(db_path),
                readers,
                ..
            } => {
                let conn = {
                    let mut pool = readers.lock();
                    pool.pop()
                };
                let conn = match conn {
                    Some(c) => c,
                    None => open_readonly_connection(db_path)?,
                };

                let result = f(&conn);
                let mut pool = readers.lock();
                if pool.len() < MAX_READ_POOL_SIZE {
                    pool.push(conn);
                }
                result
            }
        }
    }

    /// 在单写事务（`UnitOfWork`）内执行变更操作，闭包返回 `Ok` 时自动提交。
    ///
    /// # Errors
    /// 开启事务、执行闭包或提交事务失败时返回 [`AppError`]。
    pub fn write<F, R>(&self, f: F) -> Result<R, AppError>
    where
        F: FnOnce(&UnitOfWork<'_>) -> Result<R, AppError>,
    {
        match &self.inner.state {
            DbState::Broken(reason) => Err(AppError::with_detail(ErrorCode::Io, reason.clone())),
            DbState::Ready { writer, .. } => {
                let mut writer = writer.lock();
                let tx = writer
                    .transaction()
                    .map_err(|err| map_sql_err("开启数据库写事务", err))?;
                let uow = UnitOfWork::new(tx);
                let result = f(&uow)?;
                uow.commit()?;
                Ok(result)
            }
        }
    }

    /// 执行停机收尾：释放只读连接池并在写连接上触发 WAL `TRUNCATE` 检查点。
    pub fn shutdown(&self) {
        if let DbState::Ready {
            db_path,
            writer,
            readers,
        } = &self.inner.state
        {
            readers.lock().clear();
            if db_path.is_some() {
                let writer = writer.lock();
                if let Err(err) = writer.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
                    log::warn!("停机执行 SQLite WAL checkpoint 失败: {err}");
                }
            }
        }
    }
}

fn configure_writer(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|err| map_sql_err("配置数据库 WAL 参数", err))
}

fn open_readonly_connection(db_path: &Path) -> Result<Connection, AppError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|err| map_sql_err("打开只读数据库连接", err))?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|err| map_sql_err("配置只读连接参数", err))?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::{ChangeOp, DbHandle};

    #[test]
    fn migrations_and_uow_increment_revision_and_write_change_log() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let db = DbHandle::open(dir.path().join("transom.db")).expect("打开数据库失败");

        db.write(|uow| {
            let rev1 = uow.next_revision()?;
            let rev2 = uow.next_revision()?;
            let rev3 = uow.next_revision()?;
            assert_eq!((rev1, rev2, rev3), (1, 2, 3));
            uow.record_change(
                "session",
                "s-1",
                ChangeOp::Upsert,
                rev1,
                "{\"name\":\"test\"}",
            )?;
            // 未启用同步通道的实体不向 change_log 写入无人消费的日志。
            uow.record_change("known_host", "kh-1", ChangeOp::Upsert, rev2, "{}")
        })
        .expect("执行写事务失败");

        let (count, persisted_rev): (i64, i64) = db
            .read(|conn| {
                let c = conn
                    .query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
                    .map_err(|e| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            e.to_string(),
                        )
                    })?;
                let r = conn
                    .query_row(
                        "SELECT local_revision FROM sync_meta WHERE id = 1",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            e.to_string(),
                        )
                    })?;
                Ok((c, r))
            })
            .expect("读取 change_log 失败");
        assert_eq!(count, 1);
        assert_eq!(persisted_rev, 3);
        db.shutdown();
    }
}
