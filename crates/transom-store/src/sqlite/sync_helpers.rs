//! SQLite 同步实体仓储公共辅助：活跃映射加载、序列化错误映射与统一软删除墓碑。

use std::collections::{HashMap, HashSet};

use rusqlite::params;
use transom_core::{AppError, ErrorCode};

use crate::db::{ChangeOp, DbHandle, UnitOfWork, map_sql_err};

/// 统一映射序列化/反序列化错误。
pub(crate) fn ser_err(action: &str, err: serde_json::Error) -> AppError {
    AppError::with_detail(ErrorCode::Configuration, format!("{action}失败: {err}"))
}

/// 加载带 `sort_order` 的未删除实体映射（`id -> (data_json, sort_order)`）。
pub(crate) fn load_active_ordered_map(
    uow: &UnitOfWork<'_>,
    table: &str,
) -> Result<HashMap<String, (String, i64)>, AppError> {
    let sql = format!(
        "SELECT id, data_json, sort_order FROM {table} WHERE deleted_at_ms IS NULL"
    );
    let mut stmt = uow
        .prepare(&sql)
        .map_err(|e| map_sql_err("查询活跃实体快照", e))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| map_sql_err("读取活跃实体快照", e))?;
    let mut map = HashMap::new();
    for item in rows {
        let (id, json, order) = item.map_err(|e| map_sql_err("解析活跃实体行", e))?;
        map.insert(id, (json, order));
    }
    Ok(map)
}

/// 加载未删除实体的 ID 集合。
pub(crate) fn load_active_id_set(
    uow: &UnitOfWork<'_>,
    table: &str,
) -> Result<HashSet<String>, AppError> {
    let sql = format!("SELECT id FROM {table} WHERE deleted_at_ms IS NULL");
    let mut stmt = uow
        .prepare(&sql)
        .map_err(|e| map_sql_err("查询活跃实体 ID", e))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| map_sql_err("读取活跃实体 ID", e))?;
    let mut ids = HashSet::new();
    for item in rows {
        ids.insert(item.map_err(|e| map_sql_err("解析实体 ID", e))?);
    }
    Ok(ids)
}

/// 批量软删除本次快照中已移除的实体，并同步写入 `change_log`（`Delete`）。
pub(crate) fn soft_delete_missing_entities<'a, I>(
    uow: &UnitOfWork<'_>,
    table: &str,
    entity_type: &str,
    missing_ids: I,
) -> Result<(), AppError>
where
    I: IntoIterator<Item = &'a String>,
{
    let now_ms = uow.now_ms();
    let sql = format!(
        "UPDATE {table} SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2 WHERE id = ?3"
    );
    let mut stmt = uow
        .prepare_cached(&sql)
        .map_err(|e| map_sql_err("准备软删除语句", e))?;
    for deleted_id in missing_ids {
        let rev = uow.next_revision()?;
        stmt.execute(params![now_ms, rev, deleted_id])
            .map_err(|e| map_sql_err("写入软删除墓碑", e))?;
        uow.record_change(entity_type, deleted_id, ChangeOp::Delete, rev, "")?;
    }
    Ok(())
}

/// 单行软删除指定实体并登记 `change_log`（`Delete`）。
pub(crate) fn soft_delete_single_entity(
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
            .map_err(|e| map_sql_err("执行单行软删除", e))?;
        if changed > 0 {
            uow.record_change(entity_type, id, ChangeOp::Delete, rev, "")?;
        }
        Ok(())
    })
}
