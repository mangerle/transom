//! 会话分支信息、历史分页与搜索结果的纯状态辅助。

use transom_ai_contracts::{ChatRole, SessionEntry, SessionEntryKind};

use super::{AiPanelState, ConversationBranchInfo};

impl AiPanelState {
    /// 根据会话树全部叶节点构造分支切换器条目并标记当前活动分支。
    pub(crate) fn apply_branch_leaves(
        &mut self,
        leaves: Vec<SessionEntry>,
        active_leaf_id: Option<&str>,
    ) {
        let active = active_leaf_id.map(str::to_owned);
        self.conversation.branches = leaves
            .into_iter()
            .map(|leaf| ConversationBranchInfo {
                active: active.as_deref() == Some(leaf.id.as_str()),
                label: branch_label(&leaf),
                leaf_entry_id: leaf.id,
            })
            .collect();
        self.conversation.active_leaf_id = active;
    }

    /// 重置会话导航与搜索状态（切换会话或新建对话时调用）。
    pub(crate) fn reset_conversation_navigation(&mut self) {
        self.conversation.active_leaf_id = None;
        self.conversation.branches.clear();
        self.conversation.history_has_more = false;
        self.conversation.history_loaded_entries = 0;
        self.conversation.search_open = false;
        self.conversation.search_results.clear();
        self.conversation.resource_scope = transom_core::AiConversationResourceScope::default();
        self.conversation.resource_diagnostics.clear();
        self.conversation.approval_grants.clear();
        self.conversation.resource_detail = None;
    }

    /// 当前是否处于分支可切换状态。
    pub(crate) fn has_multiple_branches(&self) -> bool {
        self.conversation.branches.len() > 1
    }
}

/// 从叶节点条目提取分支标签（优先展示最后一条正文片段）。
fn branch_label(entry: &SessionEntry) -> String {
    let raw = match &entry.kind {
        SessionEntryKind::Message {
            role: ChatRole::Assistant | ChatRole::User,
            text,
            ..
        } => text.trim().to_owned(),
        SessionEntryKind::Header { title, .. } => title.trim().to_owned(),
        SessionEntryKind::ToolRecord { summary, .. } => summary.trim().to_owned(),
        SessionEntryKind::Reasoning { .. } => rust_i18n::t!("ai.branch_reasoning_only").to_string(),
        SessionEntryKind::Compaction { .. } => rust_i18n::t!("ai.branch_compaction").to_string(),
        SessionEntryKind::Attachment { label, .. } => label.trim().to_owned(),
        SessionEntryKind::AuditNotice { label, .. } => label.trim().to_owned(),
    };
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(24).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else if head.is_empty() {
        rust_i18n::t!("ai.branch_empty").to_string()
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::AiPanelState;
    use transom_ai_contracts::{
        ChatRole, SessionEntry, SessionEntryKind, SessionScope, SessionTree,
    };

    #[test]
    fn branch_leaves_build_switchable_entries_with_active_flag() {
        let header = SessionEntry::new(
            None,
            SessionEntryKind::Header {
                title: "测试".to_owned(),
                scope: SessionScope::Global,
                model_id: "m".to_owned(),
            },
        );
        let user = SessionEntry::new(
            Some(header.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "问题".to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let a = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 A".to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let b = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 B".to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let mut tree = SessionTree::default();
        for entry in [header, user, a.clone(), b.clone()] {
            tree.push(entry);
        }
        let leaves: Vec<SessionEntry> = tree.branch_leaves().into_iter().cloned().collect();
        let mut state = AiPanelState::default();
        state.apply_branch_leaves(leaves, Some(&b.id));
        assert_eq!(state.conversation.branches.len(), 2);
        assert!(state.has_multiple_branches());
        let active = state
            .conversation
            .branches
            .iter()
            .find(|branch| branch.active)
            .expect("应标记活动分支");
        assert_eq!(active.leaf_entry_id, b.id);
        assert!(active.label.contains("回答 B"));
    }
}
