//! AI 运行期检查点的 SQLite 持久化与异常退出恢复查询。

use rusqlite::params;
use transom_ai_contracts::{AiError, RunJournalCheckpoint};

use super::AiStore;
use crate::db::map_sql_err;

/// 单个运行检查点序列化后的最大体积，防止异常长输出撑爆数据库。
pub const MAX_RUN_JOURNAL_BYTES: usize = 2 * 1024 * 1024;

impl AiStore {
    /// 覆盖式保存一次运行的最新检查点（调用方在真实变更时按节流/立即策略调用）。
    ///
    /// # Errors
    /// 序列化超限或数据库写入失败时返回 [`AiError::StorageFailed`]。
    pub fn save_run_checkpoint(&self, checkpoint: &RunJournalCheckpoint) -> Result<(), AiError> {
        let payload = serde_json::to_string(checkpoint).map_err(|err| AiError::StorageFailed {
            target: "ai_run_journals".to_owned(),
            reason: format!("序列化 AI 运行检查点失败: {err}"),
        })?;
        if payload.len() > MAX_RUN_JOURNAL_BYTES {
            return Err(AiError::StorageFailed {
                target: "ai_run_journals".to_owned(),
                reason: format!(
                    "AI 运行检查点超过体积上限（实际 {} 字节，上限 {MAX_RUN_JOURNAL_BYTES} 字节）",
                    payload.len()
                ),
            });
        }
        self.db
            .write(|uow| {
                uow.execute(
                    "INSERT INTO ai_run_journals
                     (run_id, conversation_id, checkpoint_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(run_id) DO UPDATE SET
                       conversation_id = excluded.conversation_id,
                       checkpoint_json = excluded.checkpoint_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        checkpoint.run_id,
                        checkpoint.conversation_id,
                        payload,
                        uow.now_ms(),
                    ],
                )
                .map_err(|err| map_sql_err("写入 AI 运行检查点", err))?;
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_run_journals".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 按更新时间升序读取全部未结算运行检查点，供进程启动时恢复。
    ///
    /// # Errors
    /// 数据库查询或 JSON 解析失败时返回 [`AiError::StorageFailed`]。
    pub fn load_pending_run_checkpoints(&self) -> Result<Vec<RunJournalCheckpoint>, AiError> {
        self.db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT checkpoint_json FROM ai_run_journals
                         ORDER BY updated_at_ms ASC, rowid ASC",
                    )
                    .map_err(|err| map_sql_err("准备查询 AI 运行检查点", err))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|err| map_sql_err("查询 AI 运行检查点", err))?;
                let mut out = Vec::new();
                for row in rows {
                    let raw = row.map_err(|err| map_sql_err("读取 AI 运行检查点", err))?;
                    let checkpoint =
                        serde_json::from_str::<RunJournalCheckpoint>(&raw).map_err(|err| {
                            map_sql_err(
                                "解析 AI 运行检查点",
                                rusqlite::Error::InvalidParameterName(err.to_string()),
                            )
                        })?;
                    out.push(checkpoint);
                }
                Ok(out)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_run_journals".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 删除指定运行的检查点（正常结算或恢复完成后调用）。
    ///
    /// # Errors
    /// 数据库写入失败时返回 [`AiError::StorageFailed`]。
    pub fn remove_run_checkpoint(&self, run_id: &str) -> Result<(), AiError> {
        self.db
            .write(|uow| {
                uow.execute("DELETE FROM ai_run_journals WHERE run_id = ?1", [run_id])
                    .map_err(|err| map_sql_err("删除 AI 运行检查点", err))?;
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_run_journals".to_owned(),
                reason: err.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::AiStore;
    use transom_ai_contracts::{RunJournalCheckpoint, RunJournalEventKind};

    #[test]
    fn journal_checkpoint_round_trips_and_clears_after_remove() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let mut checkpoint =
            RunJournalCheckpoint::new("run-1", "conv-1", "model-a", Some("entry-1".to_owned()));
        checkpoint.push_event(RunJournalEventKind::Started);
        checkpoint.append_text("部分正文");
        checkpoint.append_reasoning("部分思考");
        store
            .save_run_checkpoint(&checkpoint)
            .expect("保存检查点失败");

        let reopened = AiStore::with_root(dir.path().to_path_buf());
        let pending = reopened
            .load_pending_run_checkpoints()
            .expect("读取待恢复检查点失败");
        assert_eq!(pending, vec![checkpoint]);
        reopened.remove_run_checkpoint("run-1").expect("删除失败");
        assert!(
            reopened
                .load_pending_run_checkpoints()
                .expect("读取失败")
                .is_empty()
        );
    }
}
