//! AI 对话索引与树状会话消息条目的 SQLite 持久化。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::{
    AcpSessionBinding, AiError, ConversationSummary, SessionEntry, SessionScope, SessionTree,
};
use transom_core::{AppError, ErrorCode};

use super::AiStore;
use crate::db::{ChangeOp, UnitOfWork, map_sql_err};

/// 单条会话记录的最大体积，避免一次超长工具输出撑爆数据库事务。
const MAX_SESSION_ENTRY_BYTES: usize = 4 * 1024 * 1024;

impl AiStore {
    /// 读取全部未删除的对话摘要列表，返回共享不可变引用（按更新时间倒序）。
    pub fn load_index_arc(&self) -> Result<Arc<Vec<ConversationSummary>>, AiError> {
        let _guard = self.index_lock.lock();
        if let Some((cached, _)) = self.index_cache.lock().as_ref() {
            return Ok(cached.clone());
        }
        let list = self
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT data_json FROM ai_conversations
                         WHERE deleted_at_ms IS NULL
                         ORDER BY updated_at_ms DESC, rowid DESC",
                    )
                    .map_err(|e| map_sql_err("准备查询 AI 对话索引语句", e))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| map_sql_err("查询 AI 对话索引", e))?;
                let mut out = Vec::new();
                for item in rows {
                    let json = item.map_err(|e| map_sql_err("读取 AI 对话索引行", e))?;
                    if let Ok(summary) = serde_json::from_str::<ConversationSummary>(&json) {
                        out.push(summary);
                    }
                }
                out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
                Ok(out)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversations".to_owned(),
                reason: err.to_string(),
            })?;
        let arc = Arc::new(list);
        *self.index_cache.lock() = Some((arc.clone(), 0));
        Ok(arc)
    }

    /// 读取全部未删除的对话摘要列表。
    pub fn load_index(&self) -> Result<Vec<ConversationSummary>, AiError> {
        Ok((*self.load_index_arc()?).clone())
    }

    /// 返回全局全部对话摘要列表（按更新时间倒序）。
    pub fn list_all_conversations(&self) -> Result<Vec<ConversationSummary>, AiError> {
        self.load_index()
    }

    /// 按作用域筛选对话摘要列表（仅克隆命中项）。
    pub fn list_conversations_for_scope(
        &self,
        scope: &SessionScope,
    ) -> Result<Vec<ConversationSummary>, AiError> {
        let index = self.load_index_arc()?;
        Ok(index
            .iter()
            .filter(|item| &item.scope == scope)
            .cloned()
            .collect())
    }

    /// 插入或更新单个对话摘要并登记同步 `change_log`。
    pub fn upsert_conversation(&self, summary: ConversationSummary) -> Result<(), AiError> {
        let _guard = self.index_lock.lock();
        let json = serde_json::to_string(&summary).map_err(|err| AiError::StorageFailed {
            target: "ai_conversations".to_owned(),
            reason: err.to_string(),
        })?;
        let host_id = scope_host_id(&summary.scope);
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                let now_ms = uow.now_ms();
                uow.execute(
                    "INSERT INTO ai_conversations
                     (id, title, host_id, pinned, archived, data_json, created_at_ms, updated_at_ms, revision, deleted_at_ms)
                     VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?6, ?7, NULL)
                     ON CONFLICT(id) DO UPDATE SET
                       title = excluded.title,
                       host_id = excluded.host_id,
                       archived = excluded.archived,
                       data_json = excluded.data_json,
                       updated_at_ms = excluded.updated_at_ms,
                       revision = excluded.revision,
                       deleted_at_ms = NULL",
                    params![
                        summary.id,
                        summary.title,
                        host_id,
                        i64::from(summary.archived),
                        json,
                        now_ms,
                        rev,
                    ],
                )
                .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                uow.record_change("ai_conversation", &summary.id, ChangeOp::Upsert, rev, &json)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversations".to_owned(),
                reason: err.to_string(),
            })?;
        *self.index_cache.lock() = None;
        Ok(())
    }

    /// 原子更新指定对话的活动叶节点 ID 与更新时间。
    pub fn update_conversation_leaf(
        &self,
        conversation_id: &str,
        active_leaf_id: Option<String>,
        updated_at: String,
    ) -> Result<(), AiError> {
        self.mutate_conversation(conversation_id, |summary| {
            summary.active_leaf_id = active_leaf_id;
            summary.updated_at = updated_at;
        })
    }

    /// 切换指定对话的归档状态。
    pub fn set_conversation_archived(
        &self,
        conversation_id: &str,
        archived: bool,
    ) -> Result<(), AiError> {
        self.mutate_conversation(conversation_id, |summary| {
            summary.archived = archived;
        })
    }

    /// 重命名指定对话标题。
    pub fn rename_conversation(
        &self,
        conversation_id: &str,
        new_title: &str,
    ) -> Result<(), AiError> {
        self.mutate_conversation(conversation_id, |summary| {
            summary.title = new_title.to_owned();
        })
    }

    /// 读取指定对话当前保存的 ACP 外部会话绑定。
    pub fn acp_binding(&self, conversation_id: &str) -> Result<Option<AcpSessionBinding>, AiError> {
        Ok(self
            .load_index_arc()?
            .iter()
            .find(|summary| summary.id == conversation_id)
            .and_then(|summary| summary.acp_session.clone()))
    }

    /// 更新指定对话的 ACP 外部会话绑定。
    pub fn set_acp_binding(
        &self,
        conversation_id: &str,
        binding: Option<AcpSessionBinding>,
    ) -> Result<(), AiError> {
        self.mutate_conversation(conversation_id, move |summary| {
            summary.acp_session = binding;
        })
    }

    /// 软删除指定对话索引并清理其会话条目。
    pub fn delete_conversation(&self, conversation_id: &str) -> Result<(), AiError> {
        let _guard = self.index_lock.lock();
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                let now_ms = uow.now_ms();
                let changed = uow
                    .execute(
                        "UPDATE ai_conversations SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2
                         WHERE id = ?3 AND deleted_at_ms IS NULL",
                        params![now_ms, rev, conversation_id],
                    )
                    .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                uow.execute(
                    "DELETE FROM ai_conversation_entries WHERE conversation_id = ?1",
                    [conversation_id],
                )
                .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                uow.execute(
                    "DELETE FROM ai_conversation_view_states WHERE conversation_id = ?1",
                    [conversation_id],
                )
                .map_err(|e| map_sql_err("清理 AI 对话阅读状态", e))?;
                uow.execute(
                    "DELETE FROM ai_run_journals WHERE conversation_id = ?1",
                    [conversation_id],
                )
                .map_err(|e| map_sql_err("清理 AI 运行检查点", e))?;
                uow.execute(
                    "DELETE FROM ai_conversation_goals WHERE conversation_id = ?1",
                    [conversation_id],
                )
                .map_err(|e| map_sql_err("清理 AI 会话目标", e))?;
                uow.execute(
                    "DELETE FROM ai_conversation_resource_scopes WHERE conversation_id = ?1",
                    [conversation_id],
                )
                .map_err(|e| map_sql_err("清理 AI 会话资源范围", e))?;
                if changed > 0 {
                    uow.record_change(
                        "ai_conversation",
                        conversation_id,
                        ChangeOp::Delete,
                        rev,
                        "",
                    )?;
                }
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversations".to_owned(),
                reason: err.to_string(),
            })?;
        *self.index_cache.lock() = None;
        Ok(())
    }

    /// 读取指定对话的树状会话记录。
    pub fn load_session_tree(&self, conversation_id: &str) -> Result<SessionTree, AiError> {
        let active_leaf_id = self
            .load_index_arc()?
            .iter()
            .find(|summary| summary.id == conversation_id)
            .and_then(|summary| summary.active_leaf_id.clone());
        let joined = self
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT payload_json FROM ai_conversation_entries
                         WHERE conversation_id = ?1
                         ORDER BY seq ASC, rowid ASC",
                    )
                    .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                let rows = stmt
                    .query_map([conversation_id], |row| row.get::<_, String>(0))
                    .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                let mut buf = String::new();
                for item in rows {
                    let line =
                        item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    buf.push_str(&line);
                    buf.push('\n');
                }
                Ok(buf)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_entries".to_owned(),
                reason: err.to_string(),
            })?;
        if joined.is_empty() {
            return Ok(SessionTree::default());
        }
        SessionTree::from_jsonl_with_active_leaf(&joined, active_leaf_id.as_deref())
    }

    /// 预解析会话标识（SQLite 后端无需创建目录，仅保留兼容签名）。
    pub fn prepare_session_path(&self, conversation_id: &str) -> Result<PathBuf, AiError> {
        Ok(PathBuf::from(conversation_id))
    }

    /// 批量向指定对话追加多条树状会话记录并登记同步 `change_log`。
    pub fn append_session_entries_prepared(
        &self,
        conversation_id: &str,
        _path: &Path,
        entries: &[SessionEntry],
    ) -> Result<(), AiError> {
        self.append_session_entries(conversation_id, entries)
    }

    /// 批量向指定对话追加多条树状会话记录。
    pub fn append_session_entries(
        &self,
        conversation_id: &str,
        entries: &[SessionEntry],
    ) -> Result<(), AiError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut encoded = Vec::with_capacity(entries.len());
        for entry in entries {
            let line = SessionTree::encode_entry(entry)?;
            if line.len() > MAX_SESSION_ENTRY_BYTES {
                return Err(AiError::StorageFailed {
                    target: conversation_id.to_owned(),
                    reason: format!(
                        "单条会话记录超过体积上限（实际 {} 字节，上限 {MAX_SESSION_ENTRY_BYTES} 字节）",
                        line.len()
                    ),
                });
            }
            encoded.push((entry, line));
        }
        self.db
            .write(|uow| {
                let base_seq: i64 = uow
                    .query_row(
                        "SELECT COALESCE(MAX(seq), 0) + 1 FROM ai_conversation_entries WHERE conversation_id = ?1",
                        [conversation_id],
                        |r| r.get(0),
                    )
                    .map_err(|e| map_sql_err("查询 AI 对话最大序号", e))?;
                let now_ms = uow.now_ms();
                let mut stmt = uow
                    .prepare_cached(
                        "INSERT OR REPLACE INTO ai_conversation_entries
                         (id, conversation_id, parent_id, seq, kind, payload_json, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    )
                    .map_err(|e| map_sql_err("准备写入 AI 对话条目语句", e))?;
                for (offset, (entry, line)) in encoded.iter().enumerate() {
                    let rev = uow.next_revision()?;
                    let seq = base_seq.saturating_add(offset as i64);
                    stmt.execute(params![
                        entry.id,
                        conversation_id,
                        entry.parent_id,
                        seq,
                        "entry",
                        line,
                        now_ms
                    ])
                    .map_err(|e| map_sql_err("写入 AI 对话条目", e))?;
                    uow.record_change("ai_entry", &entry.id, ChangeOp::Upsert, rev, line)?;
                }
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversation_entries".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 向指定对话追加单条会话记录。
    pub fn append_session_entry(
        &self,
        conversation_id: &str,
        entry: &SessionEntry,
    ) -> Result<(), AiError> {
        self.append_session_entries(conversation_id, std::slice::from_ref(entry))
    }

    fn mutate_conversation<F>(&self, conversation_id: &str, f: F) -> Result<(), AiError>
    where
        F: FnOnce(&mut ConversationSummary),
    {
        let _guard = self.index_lock.lock();
        self.db
            .write(|uow| {
                let raw: Option<String> = uow
                    .query_row(
                        "SELECT data_json FROM ai_conversations WHERE id = ?1 AND deleted_at_ms IS NULL",
                        [conversation_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| map_sql_err("写入 AI 对话摘要", e))?;
                let Some(raw) = raw else {
                    return Ok(());
                };
                let mut summary: ConversationSummary = serde_json::from_str(&raw)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                f(&mut summary);
                update_summary_row(uow, &summary)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_conversations".to_owned(),
                reason: err.to_string(),
            })?;
        *self.index_cache.lock() = None;
        Ok(())
    }
}

fn update_summary_row(uow: &UnitOfWork<'_>, summary: &ConversationSummary) -> Result<(), AppError> {
    let json = serde_json::to_string(summary)
        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
    let rev = uow.next_revision()?;
    uow.execute(
        "UPDATE ai_conversations
         SET title = ?1, archived = ?2, data_json = ?3, updated_at_ms = ?4, revision = ?5
         WHERE id = ?6",
        params![
            summary.title,
            i64::from(summary.archived),
            json,
            uow.now_ms(),
            rev,
            summary.id,
        ],
    )
    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    uow.record_change("ai_conversation", &summary.id, ChangeOp::Upsert, rev, &json)
}

fn scope_host_id(scope: &SessionScope) -> Option<String> {
    match scope {
        SessionScope::Host(host_id) => Some(host_id.clone()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
