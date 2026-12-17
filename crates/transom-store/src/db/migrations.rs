//! SQLite 版本化 Schema 迁移器。

use chrono::Utc;
use rusqlite::Connection;
use transom_core::{AppError, ErrorCode};
use uuid::Uuid;

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("0001_init.sql")),
    (2, include_str!("0002_git_folders.sql")),
    (3, include_str!("0003_ai_conversation_view_state.sql")),
    (4, include_str!("0004_ai_run_journal.sql")),
    (5, include_str!("0005_ai_goals.sql")),
    (6, include_str!("0006_ai_conversation_resources.sql")),
];

/// 在写连接上按序执行尚未应用的数据库迁移，并确保 `sync_meta` 初始化行存在。
///
/// # Errors
/// 任何 SQL 执行或事务提交失败时返回 [`AppError`]。
pub(crate) fn run_migrations(conn: &mut Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version       INTEGER PRIMARY KEY,
            applied_at_ms INTEGER NOT NULL
        );",
    )
    .map_err(|err| map_sql_err("初始化迁移版本表", err))?;

    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sql_err("查询当前数据库版本", err))?;

    let now_ms = Utc::now().timestamp_millis();
    for &(version, sql) in MIGRATIONS {
        if version <= current {
            continue;
        }
        let tx = conn
            .transaction()
            .map_err(|err| map_sql_err("开启数据库迁移事务", err))?;
        tx.execute_batch(sql)
            .map_err(|err| map_sql_err(&format!("执行迁移脚本 v{version}"), err))?;
        tx.execute(
            "INSERT OR IGNORE INTO sync_meta (id, device_id, local_revision, last_pushed_seq, remote_cursor)
             VALUES (1, ?1, 0, 0, '')",
            [Uuid::new_v4().to_string()],
        )
        .map_err(|err| map_sql_err("初始化 sync_meta 默认设备行", err))?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
            rusqlite::params![version, now_ms],
        )
        .map_err(|err| map_sql_err(&format!("记录迁移版本 v{version}"), err))?;
        tx.commit()
            .map_err(|err| map_sql_err(&format!("提交迁移事务 v{version}"), err))?;
        log::info!("数据库 Schema 已迁移至版本 v{version}");
    }
    Ok(())
}

pub(crate) fn map_sql_err(action: &str, err: rusqlite::Error) -> AppError {
    let code = match &err {
        rusqlite::Error::SqliteFailure(ffi_err, _) => match ffi_err.code {
            rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase => {
                ErrorCode::StorageCorrupt
            }
            rusqlite::ErrorCode::ConstraintViolation => ErrorCode::Configuration,
            _ => ErrorCode::Io,
        },
        _ => ErrorCode::Io,
    };
    AppError::with_detail(code, format!("{action}失败: {err}"))
}
