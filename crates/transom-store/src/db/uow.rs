//! 统一写事务单元（`UnitOfWork`）：强制同步实体写入与 `change_log` 保持原子一致。

use std::cell::Cell;
use std::ops::Deref;

use chrono::Utc;
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};
use transom_core::AppError;

use super::migrations::map_sql_err;

/// 当前已接入云同步消费通道的实体类型集合。
///
/// 未接入云同步的实体（如 `api_project`、`known_host`、`ai_conversation`、
/// `app_settings_domain`、`ai_settings`）仍维护表内 `revision` 与软删除墓碑，
/// 但不向 `change_log` 写入无人消费的日志，彻底杜绝日志无限积压。
pub const SYNC_ENABLED_ENTITY_TYPES: &[&str] = &["session", "session_folder", "catalog_extras"];

/// 判断指定实体类型是否已启用增量变更日志。
pub fn is_sync_channel_enabled(entity_type: &str) -> bool {
    SYNC_ENABLED_ENTITY_TYPES.contains(&entity_type)
}

/// 同步变更操作类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeOp {
    Upsert,
    Delete,
}

impl ChangeOp {
    fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Delete => "delete",
        }
    }
}

/// 包裹 SQLite 写事务的单位工作对象。
///
/// 设计原理（Why）：
/// - 任何参与跨设备同步的仓储写入必须经由 `UnitOfWork` 获取新 `revision` 并登记
///   `change_log`，从结构上杜绝“业务表已修改但同步日志漏记”的不一致。
pub struct UnitOfWork<'conn> {
    tx: Transaction<'conn>,
    now_ms: i64,
    cached_revision: Cell<Option<i64>>,
    revision_dirty: Cell<bool>,
}

impl<'conn> UnitOfWork<'conn> {
    pub(crate) fn new(tx: Transaction<'conn>) -> Self {
        Self {
            tx,
            now_ms: Utc::now().timestamp_millis(),
            cached_revision: Cell::new(None),
            revision_dirty: Cell::new(false),
        }
    }

    /// 当前事务统一时间戳（UTC 毫秒）。
    pub fn now_ms(&self) -> i64 {
        self.now_ms
    }

    /// 递增本机单调修订号并返回新值（事务内内存递增，提交前统一回写 `sync_meta`）。
    pub fn next_revision(&self) -> Result<i64, AppError> {
        let current = match self.cached_revision.get() {
            Some(rev) => rev,
            None => self
                .tx
                .query_row(
                    "SELECT local_revision FROM sync_meta WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(|err| map_sql_err("读取最新同步修订号", err))?,
        };
        let next = current.saturating_add(1);
        self.cached_revision.set(Some(next));
        self.revision_dirty.set(true);
        Ok(next)
    }

    /// 登记一条增量同步变更日志（须传入当次写入分配的 `revision` 与序列化载荷）。
    ///
    /// 仅对已启用同步通道（[`is_sync_channel_enabled`]）的实体写入 `change_log`。
    pub fn record_change(
        &self,
        entity_type: &str,
        entity_id: &str,
        op: ChangeOp,
        revision: i64,
        payload_for_hash: &str,
    ) -> Result<(), AppError> {
        if !is_sync_channel_enabled(entity_type) {
            return Ok(());
        }
        use std::fmt::Write as _;
        let mut hasher = Sha256::new();
        hasher.update(payload_for_hash.as_bytes());
        let digest = hasher.finalize();
        let mut payload_hash = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(&mut payload_hash, "{byte:02x}");
        }
        let mut stmt = self
            .tx
            .prepare_cached(
                "INSERT INTO change_log (entity_type, entity_id, op, revision, payload_hash, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(|err| map_sql_err("准备写入同步变更日志语句", err))?;
        stmt.execute(params![
            entity_type,
            entity_id,
            op.as_str(),
            revision,
            payload_hash,
            self.now_ms
        ])
        .map_err(|err| map_sql_err("写入同步变更日志", err))?;
        Ok(())
    }

    /// 提交当前工作单元（若事务内分配了新修订号，先一次性写回 `sync_meta`）。
    pub fn commit(self) -> Result<(), AppError> {
        if self.revision_dirty.get()
            && let Some(rev) = self.cached_revision.get()
        {
            self.tx
                .execute(
                    "UPDATE sync_meta SET local_revision = ?1 WHERE id = 1",
                    [rev],
                )
                .map_err(|err| map_sql_err("更新本机同步修订号", err))?;
        }
        self.tx
            .commit()
            .map_err(|err| map_sql_err("提交数据库写事务", err))
    }
}

impl<'conn> Deref for UnitOfWork<'conn> {
    type Target = Transaction<'conn>;

    fn deref(&self) -> &Self::Target {
        &self.tx
    }
}
