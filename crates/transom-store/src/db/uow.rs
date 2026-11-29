//! 统一写事务单元（`UnitOfWork`）：强制同步实体写入与 `change_log` 保持原子一致。

use std::ops::Deref;

use chrono::Utc;
use rusqlite::{Transaction, params};
use sha2::{Digest, Sha256};
use transom_core::AppError;

use super::migrations::map_sql_err;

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
}

impl<'conn> UnitOfWork<'conn> {
    pub(crate) fn new(tx: Transaction<'conn>) -> Self {
        Self {
            tx,
            now_ms: Utc::now().timestamp_millis(),
        }
    }

    /// 当前事务统一时间戳（UTC 毫秒）。
    pub fn now_ms(&self) -> i64 {
        self.now_ms
    }

    /// 递增本机单调修订号并返回新值。
    pub fn next_revision(&self) -> Result<i64, AppError> {
        self.tx
            .execute(
                "UPDATE sync_meta SET local_revision = local_revision + 1 WHERE id = 1",
                [],
            )
            .map_err(|err| map_sql_err("递增本机同步修订号", err))?;
        self.tx
            .query_row(
                "SELECT local_revision FROM sync_meta WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|err| map_sql_err("读取最新同步修订号", err))
    }

    /// 登记一条增量同步变更日志（须传入当次写入分配的 `revision` 与序列化载荷）。
    pub fn record_change(
        &self,
        entity_type: &str,
        entity_id: &str,
        op: ChangeOp,
        revision: i64,
        payload_for_hash: &str,
    ) -> Result<(), AppError> {
        use std::fmt::Write as _;
        let mut hasher = Sha256::new();
        hasher.update(payload_for_hash.as_bytes());
        let digest = hasher.finalize();
        let mut payload_hash = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(&mut payload_hash, "{byte:02x}");
        }
        self.tx
            .execute(
                "INSERT INTO change_log (entity_type, entity_id, op, revision, payload_hash, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    entity_type,
                    entity_id,
                    op.as_str(),
                    revision,
                    payload_hash,
                    self.now_ms
                ],
            )
            .map_err(|err| map_sql_err("写入同步变更日志", err))?;
        Ok(())
    }

    /// 提交当前工作单元。
    pub fn commit(self) -> Result<(), AppError> {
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
