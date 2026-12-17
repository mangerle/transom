//! 会话分支、分叉与历史分页读取。
//!
//! 设计原理（Why）：
//! - 分支与分叉语义依赖 `SessionTree` 的父子链，放在存储层集中完成可保证索引中的
//!   `active_leaf_id` 与条目追加在同一事务边界内一致；
//! - 历史分页使用递归 CTE 以叶节点为原点按深度取一页祖先，避免超长会话一次性
//!   反序列化整条分支，界面可逐页向前加载并保持滚动锚点。

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::{AiError, ConversationSummary, SessionEntry, SessionEntryKind};

use super::AiStore;
use crate::db::map_sql_err;

/// 一页历史分支条目（按时间正序）及是否还有更早记录。
#[derive(Clone, Debug)]
pub struct BranchPage {
    pub entries: Vec<SessionEntry>,
    pub has_more: bool,
}

impl AiStore {
    /// 从当前活动叶节点向根方向分页读取最近的一页条目。
    ///
    /// `offset_from_leaf` 为已加载的最近条目数，下一页返回更早的 `limit` 条记录；
    /// 返回条目按时间正序排列，便于直接合并到消息列表头部。
    ///
    /// # Errors
    /// 对话索引、SQLite 查询或条目反序列化失败时返回存储错误。
    pub fn load_session_branch_page(
        &self,
        conversation_id: &str,
        leaf_entry_id: Option<&str>,
        offset_from_leaf: usize,
        limit: usize,
    ) -> Result<BranchPage, AiError> {
        let summary = self
            .load_index_arc()?
            .iter()
            .find(|summary| summary.id == conversation_id)
            .cloned();
        let Some(summary) = summary else {
            return Ok(BranchPage {
                entries: Vec::new(),
                has_more: false,
            });
        };
        let explicit_leaf = leaf_entry_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let leaf_id = match explicit_leaf.or(summary.active_leaf_id) {
            Some(leaf_id) => Some(leaf_id),
            None => self
                .db
                .read(|conn| {
                    conn.query_row(
                        "SELECT id FROM ai_conversation_entries
                         WHERE conversation_id = ?1
                         ORDER BY seq DESC, rowid DESC LIMIT 1",
                        [conversation_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(|err| map_sql_err("查询会话默认叶节点", err))
                })
                .map_err(|err| AiError::StorageFailed {
                    target: format!("会话分页 {conversation_id}"),
                    reason: err.to_string(),
                })?,
        };
        let Some(leaf_id) = leaf_id else {
            return Ok(BranchPage {
                entries: Vec::new(),
                has_more: false,
            });
        };
        let limit = limit.max(1);
        let offset = i64::try_from(offset_from_leaf).unwrap_or(i64::MAX);
        let end = offset
            .saturating_add(i64::try_from(limit).unwrap_or(i64::MAX))
            .saturating_add(1);
        let rows: Vec<String> = self
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "WITH RECURSIVE chain(id, parent_id, payload_json, depth) AS (
                            SELECT id, parent_id, payload_json, 0
                            FROM ai_conversation_entries
                            WHERE conversation_id = ?1 AND id = ?2
                            UNION ALL
                            SELECT e.id, e.parent_id, e.payload_json, c.depth + 1
                            FROM ai_conversation_entries e
                            JOIN chain c ON e.id = c.parent_id
                            WHERE e.conversation_id = ?1
                         )
                         SELECT payload_json FROM chain
                         WHERE depth >= ?3 AND depth < ?4
                         ORDER BY depth DESC",
                    )
                    .map_err(|err| map_sql_err("准备分页查询会话分支", err))?;
                let mapped = stmt
                    .query_map(params![conversation_id, leaf_id, offset, end], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(|err| map_sql_err("查询会话分支分页", err))?;
                let mut out = Vec::new();
                for item in mapped {
                    out.push(item.map_err(|err| map_sql_err("读取会话分支分页行", err))?);
                }
                Ok(out)
            })
            .map_err(|err| AiError::StorageFailed {
                target: format!("会话分支分页 {conversation_id}"),
                reason: err.to_string(),
            })?;
        let mut has_more = false;
        let mut rows = rows;
        if rows.len() > limit {
            has_more = true;
            rows.remove(0);
        }
        let mut entries = Vec::with_capacity(rows.len());
        for json in rows {
            let entry = serde_json::from_str::<SessionEntry>(&json).map_err(|err| {
                AiError::StorageFailed {
                    target: format!("会话分支条目 {conversation_id}"),
                    reason: err.to_string(),
                }
            })?;
            entries.push(entry);
        }
        Ok(BranchPage { entries, has_more })
    }

    /// 读取指定对话的所有分支叶节点（没有子条目的记录）。
    ///
    /// # Errors
    /// SQLite 读取或条目反序列化失败时返回存储错误。
    pub fn load_conversation_branch_leaves(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<SessionEntry>, AiError> {
        let rows: Vec<String> = self
            .db
            .read(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT e.payload_json FROM ai_conversation_entries e
                         WHERE e.conversation_id = ?1
                           AND NOT EXISTS (
                               SELECT 1 FROM ai_conversation_entries child
                               WHERE child.conversation_id = e.conversation_id
                                 AND child.parent_id = e.id
                           )
                         ORDER BY e.seq ASC, e.rowid ASC",
                    )
                    .map_err(|err| map_sql_err("准备查询会话分支叶节点", err))?;
                let mapped = stmt
                    .query_map([conversation_id], |row| row.get::<_, String>(0))
                    .map_err(|err| map_sql_err("查询会话分支叶节点", err))?;
                let mut out = Vec::new();
                for item in mapped {
                    out.push(item.map_err(|err| map_sql_err("读取会话分支叶节点", err))?);
                }
                Ok(out)
            })
            .map_err(|err| AiError::StorageFailed {
                target: format!("会话分支叶节点 {conversation_id}"),
                reason: err.to_string(),
            })?;
        let mut leaves = Vec::with_capacity(rows.len());
        for json in rows {
            let entry = serde_json::from_str::<SessionEntry>(&json).map_err(|err| {
                AiError::StorageFailed {
                    target: format!("会话分支叶节点 {conversation_id}"),
                    reason: err.to_string(),
                }
            })?;
            leaves.push(entry);
        }
        Ok(leaves)
    }

    /// 切换对话的活动分支叶节点。
    ///
    /// # Errors
    /// 对话不存在、目标条目不在该对话中或存储写入失败时返回错误。
    pub fn switch_conversation_branch(
        &self,
        conversation_id: &str,
        leaf_entry_id: &str,
    ) -> Result<(), AiError> {
        let tree = self.load_session_tree(conversation_id)?;
        if tree.entry_by_id(leaf_entry_id).is_none() {
            return Err(AiError::StorageFailed {
                target: format!("切换会话分支 {conversation_id}"),
                reason: format!("目标分支节点 {leaf_entry_id} 不存在"),
            });
        }
        self.update_conversation_leaf(
            conversation_id,
            Some(leaf_entry_id.to_owned()),
            chrono::Utc::now().to_rfc3339(),
        )
    }

    /// 从源会话的指定消息节点分叉出继承此前上下文的新对话。
    ///
    /// # Errors
    /// 源会话或节点不存在、新条目或索引写入失败时返回错误；写入失败会清理新建对话。
    pub fn fork_conversation(
        &self,
        source_conversation_id: &str,
        entry_id: &str,
    ) -> Result<ConversationSummary, AiError> {
        let summary = self
            .load_index_arc()?
            .iter()
            .find(|item| item.id == source_conversation_id)
            .cloned()
            .ok_or_else(|| AiError::StorageFailed {
                target: format!("分叉会话 {source_conversation_id}"),
                reason: "源对话索引条目不存在".to_owned(),
            })?;
        let tree = self.load_session_tree(source_conversation_id)?;
        let branch = tree.branch_to_entry(entry_id);
        if branch.is_empty() {
            return Err(AiError::StorageFailed {
                target: format!("分叉会话 {source_conversation_id}"),
                reason: format!("指定消息节点 {entry_id} 不存在"),
            });
        }
        let header = branch.iter().find_map(|entry| match &entry.kind {
            SessionEntryKind::Header {
                title,
                scope,
                model_id,
            } => Some((title.clone(), scope.clone(), model_id.clone())),
            _ => None,
        });
        let header_title = header
            .as_ref()
            .map(|(title, _, _)| title.clone())
            .unwrap_or_else(|| summary.title.clone());
        let scope = header
            .as_ref()
            .map(|(_, scope, _)| scope.clone())
            .unwrap_or_else(|| summary.scope.clone());
        let model_id = header
            .as_ref()
            .map(|(_, _, model_id)| model_id.clone())
            .unwrap_or_else(|| summary.model_id.clone());
        let new_conversation_id = format!("chat-{}", uuid::Uuid::new_v4());
        let title = format!("{header_title}（分支）");
        let now = chrono::Utc::now().to_rfc3339();
        let new_header = SessionEntry::new(
            None,
            SessionEntryKind::Header {
                title: title.clone(),
                scope: scope.clone(),
                model_id: model_id.clone(),
            },
        );
        let mut copied = Vec::with_capacity(branch.len());
        let mut parent_id = Some(new_header.id.clone());
        copied.push(new_header);
        for (index, entry) in branch.iter().enumerate() {
            if matches!(entry.kind, SessionEntryKind::Header { .. }) {
                if index == 0 {
                    continue;
                }
                continue;
            }
            let cloned = SessionEntry {
                id: uuid::Uuid::new_v4().to_string(),
                parent_id: parent_id.clone(),
                timestamp: now.clone(),
                kind: entry.kind.clone(),
            };
            parent_id = Some(cloned.id.clone());
            copied.push(cloned);
        }
        let active_leaf_id = copied.last().map(|entry| entry.id.clone());
        self.append_session_entries(&new_conversation_id, &copied)?;
        let new_summary = ConversationSummary {
            id: new_conversation_id.clone(),
            title,
            scope,
            model_id: summary.model_id.clone(),
            effort: summary.effort,
            updated_at: now,
            active_leaf_id,
            archived: false,
            acp_session: None,
        };
        if let Err(err) = self.upsert_conversation(new_summary.clone()) {
            if let Err(cleanup) = self.delete_conversation(&new_conversation_id) {
                log::warn!(
                    "分叉会话索引写入失败后清理新对话失败（{new_conversation_id}）: {cleanup}"
                );
            }
            return Err(err);
        }
        Ok(new_summary)
    }
}

#[cfg(test)]
mod tests {
    use super::AiStore;
    use transom_ai_contracts::{
        ChatRole, ConversationSummary, SessionEntry, SessionEntryKind, SessionScope, SessionTree,
    };

    fn seed_conversation(store: &AiStore) -> (String, String) {
        let conversation_id = "conv-branch".to_owned();
        let header = SessionEntry::new(
            None,
            SessionEntryKind::Header {
                title: "分支测试".to_owned(),
                scope: SessionScope::Global,
                model_id: "m".to_owned(),
            },
        );
        let user = SessionEntry::new(
            Some(header.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "第一个问题".to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let assistant_a = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 A".to_owned(),
                images: Vec::new(),
                model: Some("m".to_owned()),
                tokens_per_sec: None,
                usage: None,
            },
        );
        let assistant_b = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 B".to_owned(),
                images: Vec::new(),
                model: Some("m".to_owned()),
                tokens_per_sec: None,
                usage: None,
            },
        );
        store
            .append_session_entries(
                &conversation_id,
                &[header, user, assistant_a.clone(), assistant_b.clone()],
            )
            .expect("应写入分支种子");
        store
            .upsert_conversation(ConversationSummary {
                id: conversation_id.clone(),
                title: "分支测试".to_owned(),
                scope: SessionScope::Global,
                model_id: "m".to_owned(),
                effort: None,
                updated_at: chrono::Utc::now().to_rfc3339(),
                active_leaf_id: Some(assistant_b.id.clone()),
                archived: false,
                acp_session: None,
            })
            .expect("应写入索引");
        (conversation_id, assistant_a.id)
    }

    #[test]
    fn pages_branch_entries_from_leaf_and_switches_branch() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let (conversation_id, branch_a) = seed_conversation(&store);
        let first_page = store
            .load_session_branch_page(&conversation_id, None, 0, 2)
            .expect("应读取第一页");
        assert_eq!(first_page.entries.len(), 2);
        assert!(first_page.has_more);
        assert!(matches!(
            first_page.entries.last().map(|entry| &entry.kind),
            Some(SessionEntryKind::Message { text, .. }) if text == "回答 B"
        ));
        let second_page = store
            .load_session_branch_page(&conversation_id, None, 2, 2)
            .expect("应读取第二页");
        assert_eq!(second_page.entries.len(), 1);
        assert!(!second_page.has_more);
        let leaves = store
            .load_conversation_branch_leaves(&conversation_id)
            .expect("应读取叶节点");
        assert_eq!(leaves.len(), 2);
        store
            .switch_conversation_branch(&conversation_id, &branch_a)
            .expect("应切换分支");
        let summary = store
            .load_index()
            .expect("应读取索引")
            .into_iter()
            .find(|item| item.id == conversation_id)
            .expect("索引应存在");
        assert_eq!(summary.active_leaf_id.as_deref(), Some(branch_a.as_str()));
        let active = store
            .load_session_tree(&conversation_id)
            .expect("应读取会话树")
            .active_branch()
            .last()
            .map(|entry| entry.kind.clone());
        assert!(matches!(
            active,
            Some(SessionEntryKind::Message { text, .. }) if text == "回答 A"
        ));
    }

    #[test]
    fn fork_copies_prefix_and_creates_new_active_conversation() {
        let dir = tempfile::tempdir().expect("应创建临时目录");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let (conversation_id, branch_a) = seed_conversation(&store);
        let forked = store
            .fork_conversation(&conversation_id, &branch_a)
            .expect("应分叉成功");
        assert_ne!(forked.id, conversation_id);
        let tree = store
            .load_session_tree(&forked.id)
            .expect("应读取分叉会话")
            .active_branch()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let texts: Vec<&str> = tree
            .iter()
            .filter_map(|entry| match &entry.kind {
                SessionEntryKind::Message { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["第一个问题", "回答 A"]);
        let encoded = tree
            .iter()
            .map(|entry| SessionTree::encode_entry(entry).expect("应可编码"))
            .collect::<Vec<_>>();
        assert_eq!(encoded.len(), 3);
    }
}
