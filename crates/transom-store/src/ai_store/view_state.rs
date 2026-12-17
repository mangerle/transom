//! AI 对话阅读位置与卡片展开状态的 SQLite 读写。

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::{AiError, ConversationViewState};

use super::AiStore;
use crate::db::map_sql_err;

impl AiStore {
    /// 读取指定对话持久化的阅读位置与卡片展开状态。
    ///
    /// # Errors
    /// 数据库查询或 JSON 反序列化失败时返回 [`AiError::StorageFailed`]。
    pub fn load_conversation_view_state(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ConversationViewState>, AiError> {
        let raw: Option<String> = self
            .db
            .read(|conn| {
                conn.query_row(
                    "SELECT state_json FROM ai_conversation_view_states WHERE conversation_id = ?1",
                    [conversation_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| map_sql_err("读取 AI 对话阅读状态", err))
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_view_states".to_owned(),
                reason: err.to_string(),
            })?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        serde_json::from_str(&raw)
            .map(Some)
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_view_states".to_owned(),
                reason: format!("解析 AI 对话阅读状态失败: {err}"),
            })
    }

    /// 覆盖写入指定对话的阅读位置与卡片展开状态。
    ///
    /// 该状态属于本机 UI 偏好，不更新 `ai_conversations.updated_at_ms` 也不登记
    /// `change_log`，避免滚动或折叠卡片导致会话排序抖动与无意义的同步流量。
    ///
    /// # Errors
    /// JSON 序列化或数据库写入失败时返回 [`AiError::StorageFailed`]。
    pub fn save_conversation_view_state(
        &self,
        conversation_id: &str,
        state: &ConversationViewState,
    ) -> Result<(), AiError> {
        let payload = serde_json::to_string(state).map_err(|err| AiError::StorageFailed {
            target: "ai_conversation_view_states".to_owned(),
            reason: format!("序列化 AI 对话阅读状态失败: {err}"),
        })?;
        self.db
            .write(|uow| {
                let now_ms = uow.now_ms();
                uow.execute(
                    "INSERT INTO ai_conversation_view_states
                     (conversation_id, state_json, updated_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(conversation_id) DO UPDATE SET
                       state_json = excluded.state_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![conversation_id, payload, now_ms],
                )
                .map_err(|err| map_sql_err("写入 AI 对话阅读状态", err))?;
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_view_states".to_owned(),
                reason: err.to_string(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::super::AiStore;
    use transom_ai_contracts::ConversationViewState;

    fn state(anchor: &str, offset: f32, expanded: &[&str]) -> ConversationViewState {
        ConversationViewState {
            expanded_cards: expanded.iter().map(|value| (*value).to_owned()).collect(),
            scroll_offset_y: 320.5,
            auto_scroll_locked: true,
            anchor_block_id: Some(anchor.to_owned()),
            anchor_offset_y: offset,
        }
    }

    #[test]
    fn view_state_round_trips_across_reopen_and_delete() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        assert_eq!(
            store
                .load_conversation_view_state("c-view")
                .expect("读取初始阅读状态失败"),
            None
        );
        let saved = state("msg-42", 18.25, &["tool-a", "full-out-tool-b"]);
        store
            .save_conversation_view_state("c-view", &saved)
            .expect("保存阅读状态失败");

        let reopened = AiStore::with_root(dir.path().to_path_buf());
        assert_eq!(
            reopened
                .load_conversation_view_state("c-view")
                .expect("重开后读取阅读状态失败"),
            Some(saved)
        );
        reopened
            .delete_conversation("c-view")
            .expect("删除对话失败");
        assert_eq!(
            reopened
                .load_conversation_view_state("c-view")
                .expect("删除后读取阅读状态失败"),
            None
        );
    }
}
