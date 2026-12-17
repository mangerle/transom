//! 树状会话的分支导航、分叉与当前分支搜索辅助。
//!
//! 设计原理（Why）：`SessionTree` 的核心存储只维护条目与父子关系，分支重建、分支内
//! 搜索等只读算法放到独立模块，避免 `session.rs` 继续膨胀，同时让控制平面、存储层与
//! 界面共享同一套分支/搜索语义。

use std::collections::HashMap;

use super::session::{ChatRole, SessionEntry, SessionEntryKind, SessionTree};

/// 当前分支内搜索命中的条目类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSearchHitKind {
    /// 助手回答正文。
    Assistant,
    /// 工具调用记录（摘要或输出）。
    Tool,
}

/// 当前分支内的一条搜索结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSearchHit {
    pub entry_id: String,
    pub kind: SessionSearchHitKind,
    /// 命中位置前后截取的简短预览文本。
    pub snippet: String,
}

impl SessionTree {
    /// 按 ID 查找任意条目。
    pub fn entry_by_id(&self, entry_id: &str) -> Option<&SessionEntry> {
        self.all_entries().iter().find(|entry| entry.id == entry_id)
    }

    /// 从指定条目沿父链回溯到根节点，返回按时间正序排列的分支条目。
    pub fn branch_to_entry(&self, entry_id: &str) -> Vec<&SessionEntry> {
        let by_id: HashMap<&str, &SessionEntry> = self
            .all_entries()
            .iter()
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let mut chain = Vec::new();
        let mut cursor = Some(entry_id);
        let mut guard = 0usize;
        while let Some(id) = cursor {
            if guard > self.all_entries().len() {
                break;
            }
            guard += 1;
            let Some(entry) = by_id.get(id).copied() else {
                break;
            };
            chain.push(entry);
            cursor = entry.parent_id.as_deref();
        }
        chain.reverse();
        chain
    }

    /// 返回当前活动分支中所有叶子分支；单分支会话只返回活动叶节点。
    pub fn branch_leaves(&self) -> Vec<&SessionEntry> {
        let mut has_child = HashMap::with_capacity(self.all_entries().len());
        for entry in self.all_entries() {
            if let Some(parent) = entry.parent_id.as_deref() {
                has_child.insert(parent, true);
            }
        }
        self.all_entries()
            .iter()
            .filter(|entry| !has_child.contains_key(entry.id.as_str()))
            .collect()
    }

    /// 在当前活动分支中搜索助手回答（可选包含工具输出）。
    pub fn search_active_branch(&self, query: &str, include_tools: bool) -> Vec<SessionSearchHit> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for entry in self.active_branch() {
            let (kind, text) = match &entry.kind {
                SessionEntryKind::Message {
                    role: ChatRole::Assistant,
                    text,
                    ..
                } => (SessionSearchHitKind::Assistant, text.as_str()),
                SessionEntryKind::ToolRecord {
                    summary, output, ..
                } if include_tools => {
                    let combined = format!("{summary}\n{output}");
                    if let Some(snippet) = find_snippet(&combined, &needle) {
                        hits.push(SessionSearchHit {
                            entry_id: entry.id.clone(),
                            kind: SessionSearchHitKind::Tool,
                            snippet,
                        });
                    }
                    continue;
                }
                _ => continue,
            };
            if let Some(snippet) = find_snippet(text, &needle) {
                hits.push(SessionSearchHit {
                    entry_id: entry.id.clone(),
                    kind,
                    snippet,
                });
            }
        }
        hits
    }
}

fn find_snippet(text: &str, needle_lower: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let byte_idx = lower.find(needle_lower)?;
    if byte_idx == 0 && needle_lower.is_empty() {
        return None;
    }
    // 小写转换可能改变字节长度，按字符索引重新定位命中位置，避免切片越界。
    let char_idx = lower[..byte_idx].chars().count();
    let chars: Vec<char> = text.chars().collect();
    let needle_chars = needle_lower.chars().count().max(1);
    let context = 36usize;
    let start = char_idx.saturating_sub(context);
    let end = char_idx
        .saturating_add(needle_chars)
        .saturating_add(context)
        .min(chars.len());
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    for ch in &chars[start..end] {
        if *ch == '\n' || *ch == '\r' {
            snippet.push(' ');
        } else {
            snippet.push(*ch);
        }
    }
    if end < chars.len() {
        snippet.push('…');
    }
    Some(snippet)
}

#[cfg(test)]
mod tests {
    use super::{SessionSearchHitKind, SessionTree};
    use crate::session::{ChatRole, SessionEntry, SessionEntryKind, SessionScope};

    fn tree_with_branch() -> SessionTree {
        let mut tree = SessionTree::default();
        let header = SessionEntry::new(
            None,
            SessionEntryKind::Header {
                title: "搜索测试".to_owned(),
                scope: SessionScope::Global,
                model_id: "m".to_owned(),
            },
        );
        let header_id = header.id.clone();
        tree.push(header);
        let user = SessionEntry::new(
            Some(header_id),
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "排查 Nginx".to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let user_id = user.id.clone();
        tree.push(user);
        let tool = SessionEntry::new(
            Some(user_id.clone()),
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: "systemctl status nginx".to_owned(),
                output: "Active: failed".to_owned(),
                ok: false,
                duration_ms: 10,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        );
        let tool_id = tool.id.clone();
        tree.push(tool);
        let assistant = SessionEntry::new(
            Some(tool_id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "Nginx 服务处于 failed 状态，需要重启。".to_owned(),
                images: Vec::new(),
                model: Some("m".to_owned()),
                tokens_per_sec: None,
                usage: None,
            },
        );
        tree.push(assistant);
        tree
    }

    #[test]
    fn branch_to_entry_and_leaves_follow_parent_chain() {
        let tree = tree_with_branch();
        let active = tree.active_branch();
        let assistant_id = active.last().expect("存在回答").id.clone();
        let branch = tree.branch_to_entry(&assistant_id);
        assert_eq!(branch.len(), 4);
        assert_eq!(
            branch.last().map(|entry| entry.id.as_str()),
            Some(assistant_id.as_str())
        );
        let leaves = tree.branch_leaves();
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].id, assistant_id);
    }

    #[test]
    fn search_can_exclude_or_include_tool_output() {
        let tree = tree_with_branch();
        let answers_only = tree.search_active_branch("failed", false);
        assert_eq!(answers_only.len(), 1);
        assert_eq!(answers_only[0].kind, SessionSearchHitKind::Assistant);
        let with_tools = tree.search_active_branch("failed", true);
        assert_eq!(with_tools.len(), 2);
        assert!(
            with_tools
                .iter()
                .any(|hit| hit.kind == SessionSearchHitKind::Tool)
        );
        assert!(tree.search_active_branch("   ", true).is_empty());
    }
}
