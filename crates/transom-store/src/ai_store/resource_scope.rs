//! 会话级资源允许范围的 SQLite 持久化。

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::AiError;
use transom_core::AiConversationResourceScope;

use super::AiStore;
use crate::db::{ChangeOp, map_sql_err};

const MAX_SCOPE_BYTES: usize = 256 * 1024;

impl AiStore {
    /// 保存指定会话的资源允许范围快照。
    ///
    /// # Errors
    /// 序列化、体积校验或 SQLite 写入失败时返回存储错误。
    pub fn save_conversation_resource_scope(
        &self,
        conversation_id: &str,
        scope: &AiConversationResourceScope,
    ) -> Result<(), AiError> {
        let normalized = scope.normalized();
        let json = serde_json::to_string(&normalized).map_err(|err| AiError::StorageFailed {
            target: format!("会话资源范围 {conversation_id}"),
            reason: err.to_string(),
        })?;
        if json.len() > MAX_SCOPE_BYTES {
            return Err(AiError::StorageFailed {
                target: format!("会话资源范围 {conversation_id}"),
                reason: format!("会话资源范围超过体积上限（{} 字节）", json.len()),
            });
        }
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                uow.execute(
                    "INSERT INTO ai_conversation_resource_scopes
                     (conversation_id, data_json, updated_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(conversation_id) DO UPDATE SET
                       data_json = excluded.data_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![
                        conversation_id,
                        json,
                        i64::try_from(now_ms).unwrap_or(i64::MAX)
                    ],
                )
                .map_err(|err| map_sql_err("写入会话资源范围", err))?;
                uow.record_change(
                    "ai_conversation_resource_scope",
                    conversation_id,
                    ChangeOp::Upsert,
                    rev,
                    &json,
                )
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_resource_scopes".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 读取指定会话的资源允许范围；不存在时返回 None（表示继承全局配置）。
    ///
    /// # Errors
    /// SQLite 读取或快照反序列化失败时返回存储错误。
    pub fn load_conversation_resource_scope(
        &self,
        conversation_id: &str,
    ) -> Result<Option<AiConversationResourceScope>, AiError> {
        let raw: Option<String> = self
            .db
            .read(|conn| {
                conn.query_row(
                    "SELECT data_json FROM ai_conversation_resource_scopes
                     WHERE conversation_id = ?1",
                    [conversation_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| map_sql_err("读取会话资源范围", err))
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_resource_scopes".to_owned(),
                reason: err.to_string(),
            })?;
        raw.map(|json| {
            serde_json::from_str::<AiConversationResourceScope>(&json).map_err(|err| {
                AiError::StorageFailed {
                    target: format!("会话资源范围 {conversation_id}"),
                    reason: err.to_string(),
                }
            })
        })
        .transpose()
    }

    /// 删除指定会话的资源范围（恢复继承全局配置并清理持久化记录）。
    ///
    /// # Errors
    /// SQLite 写入失败时返回存储错误。
    pub fn delete_conversation_resource_scope(&self, conversation_id: &str) -> Result<(), AiError> {
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                let changed = uow
                    .execute(
                        "DELETE FROM ai_conversation_resource_scopes WHERE conversation_id = ?1",
                        [conversation_id],
                    )
                    .map_err(|err| map_sql_err("删除会话资源范围", err))?;
                if changed > 0 {
                    uow.record_change(
                        "ai_conversation_resource_scope",
                        conversation_id,
                        ChangeOp::Delete,
                        rev,
                        "",
                    )?;
                }
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_resource_scopes".to_owned(),
                reason: err.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::AiStore;
    use transom_core::{AiConversationResourceScope, AiPanelCapability};

    #[test]
    fn saves_loads_and_deletes_resource_scope() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = AiStore::with_root(dir.path().to_path_buf());
        assert!(
            store
                .load_conversation_resource_scope("conv-1")
                .expect("应读取")
                .is_none()
        );
        let scope = AiConversationResourceScope {
            allowed_skills: Some(vec!["ops".to_owned()]),
            allowed_tools: Some(vec!["remote_exec".to_owned()]),
            allowed_mcp_servers: Some(vec!["transom".to_owned()]),
            allowed_capabilities: Some(vec![AiPanelCapability::RemoteExec]),
        };
        store
            .save_conversation_resource_scope("conv-1", &scope)
            .expect("应保存");
        let loaded = store
            .load_conversation_resource_scope("conv-1")
            .expect("应读取")
            .expect("范围应存在");
        assert_eq!(loaded, scope.normalized());
        store
            .delete_conversation_resource_scope("conv-1")
            .expect("应删除");
        assert!(
            store
                .load_conversation_resource_scope("conv-1")
                .expect("应读取")
                .is_none()
        );
    }
}
