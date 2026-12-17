//! 消息流模型辅助操作（与主模型文件分离以控制单文件行数）。

use std::collections::HashSet;

use super::MessageStreamModel;
use crate::app::ai::cards::work_group_model::chat_item_id;
use crate::app::ai::state_types::UiChatItem;

impl MessageStreamModel {
    /// 用历史会话条目整表替换当前消息流，并恢复仍存在的卡片展开状态。
    ///
    /// 只保留能对应到当前条目（含 `full-out-` 输出块与 `work-group-` 分组键）的
    /// 展开项，避免会话切换时把另一对话的展开集合误用在当前对话上。
    pub(in crate::app::ai) fn replace_items_with_expanded(
        &mut self,
        items: Vec<UiChatItem>,
        expanded_cards: HashSet<String>,
    ) {
        let valid_ids: HashSet<&str> = items.iter().map(chat_item_id).collect();
        self.expanded_cards = expanded_cards
            .into_iter()
            .filter(|key| {
                let base = key
                    .strip_prefix("full-out-")
                    .or_else(|| key.strip_prefix("work-group-"))
                    .unwrap_or(key.as_str());
                valid_ids.contains(base)
            })
            .collect();
        self.items = items;
        self.rebuild_tool_card_indices();
        self.group_revision = self.group_revision.wrapping_add(1);
        self.active_run_id = None;
        self.segment_seq = 0;
    }

    /// 将更早一页历史消息插入消息流头部，保持稳定条目 ID 与既有展开集合不变。
    pub(in crate::app::ai) fn prepend_items(&mut self, mut older: Vec<UiChatItem>) {
        if older.is_empty() {
            return;
        }
        let mut combined = Vec::with_capacity(older.len().saturating_add(self.items.len()));
        combined.append(&mut older);
        combined.append(&mut self.items);
        self.items = combined;
        self.rebuild_tool_card_indices();
        self.group_revision = self.group_revision.wrapping_add(1);
    }

    /// 查找指定助手回复之前最近的用户消息条目 ID（跳过本地乐观消息）。
    pub(in crate::app::ai) fn find_user_before_assistant(
        &self,
        assistant_entry_id: &str,
    ) -> Option<String> {
        let index = self.items.iter().position(
            |item| matches!(item, UiChatItem::AssistantText { id, .. } if id == assistant_entry_id),
        )?;
        self.items[..index]
            .iter()
            .rev()
            .find_map(|item| match item {
                UiChatItem::UserText { id, .. } if !id.starts_with("local-u-") => Some(id.clone()),
                _ => None,
            })
    }

    /// 删除指定用户消息之后的所有消息项（重新生成前切换到新分支视图）。
    pub(in crate::app::ai) fn truncate_after_item_id(&mut self, user_entry_id: &str) -> bool {
        let Some(index) = self.items.iter().position(
            |item| matches!(item, UiChatItem::UserText { id, .. } if id == user_entry_id),
        ) else {
            return false;
        };
        self.items.truncate(index.saturating_add(1));
        self.rebuild_tool_card_indices();
        self.group_revision = self.group_revision.wrapping_add(1);
        true
    }

    /// 确保指定工作组或卡片处于展开状态。
    pub(in crate::app::ai) fn ensure_expanded(&mut self, key: &str) {
        if self.expanded_cards.insert(key.to_owned()) {
            self.group_revision = self.group_revision.wrapping_add(1);
        }
    }

    /// 工具卡片从临时运行态 ID 迁移为落盘稳定 ID 时，同步迁移展开状态键。
    pub(super) fn migrate_expanded_keys(&mut self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        if self.expanded_cards.remove(old_id) {
            self.expanded_cards.insert(new_id.to_owned());
        }
        let old_full = format!("full-out-{old_id}");
        let new_full = format!("full-out-{new_id}");
        if self.expanded_cards.remove(&old_full) {
            self.expanded_cards.insert(new_full);
        }
    }
}
