//! AI 会话长期目标（Goal）的 SQLite 持久化。
//!
//! 设计原理（Why）：目标需要跨轮次与进程重启保存状态、执行时长累计与汇总，
//! 但不属于聊天消息树，单独建表可避免污染会话 JSONL 与消息投影。

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::AiError;
use transom_core::AiGoal;

use super::AiStore;
use crate::db::{ChangeOp, map_sql_err};

const MAX_GOAL_BYTES: usize = 1024 * 1024;

impl AiStore {
    /// 保存或覆盖指定会话的长期目标快照。
    ///
    /// # Errors
    /// 目标 JSON 序列化失败、体积超限或 SQLite 写入失败时返回存储错误。
    pub fn save_conversation_goal(&self, goal: &AiGoal) -> Result<(), AiError> {
        let json = serde_json::to_string(goal).map_err(|err| AiError::StorageFailed {
            target: "ai_conversation_goals".to_owned(),
            reason: err.to_string(),
        })?;
        if json.len() > MAX_GOAL_BYTES {
            return Err(AiError::StorageFailed {
                target: format!("会话目标 {}", goal.conversation_id),
                reason: format!("目标数据体积超过上限（{} 字节）", json.len()),
            });
        }
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                uow.execute(
                    "INSERT INTO ai_conversation_goals
                     (conversation_id, goal_id, data_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(conversation_id) DO UPDATE SET
                       goal_id = excluded.goal_id,
                       data_json = excluded.data_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        goal.conversation_id,
                        goal.goal_id,
                        json,
                        u64_to_i64(goal.updated_at_ms),
                    ],
                )
                .map_err(|err| map_sql_err("写入 AI 会话目标", err))?;
                uow.record_change(
                    "ai_conversation_goal",
                    &goal.conversation_id,
                    ChangeOp::Upsert,
                    rev,
                    &json,
                )
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_goals".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 读取指定会话当前的长期目标。
    ///
    /// # Errors
    /// SQLite 读取失败或快照 JSON 损坏时返回存储错误。
    pub fn load_conversation_goal(&self, conversation_id: &str) -> Result<Option<AiGoal>, AiError> {
        let raw: Option<String> = self
            .db
            .read(|conn| {
                conn.query_row(
                    "SELECT data_json FROM ai_conversation_goals WHERE conversation_id = ?1",
                    [conversation_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| map_sql_err("读取 AI 会话目标", err))
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_goals".to_owned(),
                reason: err.to_string(),
            })?;
        raw.map(|json| {
            serde_json::from_str::<AiGoal>(&json).map_err(|err| AiError::StorageFailed {
                target: format!("会话目标 {conversation_id}"),
                reason: err.to_string(),
            })
        })
        .transpose()
    }

    /// 读取全部会话目标，供控制平面启动时恢复预算计时。
    ///
    /// # Errors
    /// SQLite 读取失败或任一目标快照损坏时返回存储错误。
    pub fn load_all_conversation_goals(&self) -> Result<Vec<AiGoal>, AiError> {
        let rows: Vec<(String, String)> = self
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT conversation_id, data_json FROM ai_conversation_goals
                         ORDER BY updated_at_ms ASC, rowid ASC",
                    )
                    .map_err(|err| map_sql_err("准备查询 AI 会话目标", err))?;
                let mapped = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|err| map_sql_err("查询 AI 会话目标", err))?;
                let mut out = Vec::new();
                for item in mapped {
                    out.push(item.map_err(|err| map_sql_err("读取 AI 会话目标行", err))?);
                }
                Ok(out)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_goals".to_owned(),
                reason: err.to_string(),
            })?;
        let mut goals = Vec::with_capacity(rows.len());
        for (conversation_id, json) in rows {
            let goal =
                serde_json::from_str::<AiGoal>(&json).map_err(|err| AiError::StorageFailed {
                    target: format!("会话目标 {conversation_id}"),
                    reason: err.to_string(),
                })?;
            goals.push(goal);
        }
        Ok(goals)
    }

    /// 删除指定会话的长期目标。
    ///
    /// # Errors
    /// SQLite 写入失败时返回存储错误。
    pub fn delete_conversation_goal(&self, conversation_id: &str) -> Result<(), AiError> {
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                let changed = uow
                    .execute(
                        "DELETE FROM ai_conversation_goals WHERE conversation_id = ?1",
                        [conversation_id],
                    )
                    .map_err(|err| map_sql_err("删除 AI 会话目标", err))?;
                if changed > 0 {
                    uow.record_change(
                        "ai_conversation_goal",
                        conversation_id,
                        ChangeOp::Delete,
                        rev,
                        "",
                    )?;
                }
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_goals".to_owned(),
                reason: err.to_string(),
            })
    }
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::AiStore;
    use transom_core::{AiGoal, AiGoalDraft, AiGoalStatus};

    #[test]
    fn saves_loads_and_deletes_goal_snapshot() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let draft = AiGoalDraft {
            title: "发布新版本".to_owned(),
            ..Default::default()
        };
        let mut goal = AiGoal::create("conv-1", &draft, 10).expect("应创建目标");
        goal.pause(20);
        store.save_conversation_goal(&goal).expect("应保存目标");
        let loaded = store
            .load_conversation_goal("conv-1")
            .expect("应读取目标")
            .expect("目标应存在");
        assert_eq!(loaded.status, AiGoalStatus::Paused);
        assert_eq!(loaded.title, "发布新版本");
        assert_eq!(
            store
                .load_all_conversation_goals()
                .expect("应读取全部")
                .len(),
            1
        );
        store
            .delete_conversation_goal("conv-1")
            .expect("应删除目标");
        assert!(
            store
                .load_conversation_goal("conv-1")
                .expect("读取已删除目标不应失败")
                .is_none()
        );
    }
}
