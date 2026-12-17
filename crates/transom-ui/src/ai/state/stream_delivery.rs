//! 消息流模型的用户投递状态流转辅助方法。

use super::MessageStreamModel;
use crate::app::ai::state_types::{UiChatItem, UserMessageDelivery};

impl MessageStreamModel {
    /// 清除用户消息上的短暂投递/等待接收状态，返回是否发生变更。
    pub(in crate::app::ai) fn clear_transient_user_delivery(&mut self) -> bool {
        let mut changed = false;
        for item in &mut self.items {
            if let UiChatItem::UserText { delivery, .. } = item
                && *delivery != UserMessageDelivery::None
            {
                *delivery = UserMessageDelivery::None;
                changed = true;
            }
        }
        changed
    }

    /// 按条目 ID 更新用户消息投递状态，返回是否发生变化。
    pub(in crate::app::ai) fn set_user_delivery(
        &mut self,
        id: &str,
        delivery: UserMessageDelivery,
    ) -> bool {
        for item in &mut self.items {
            if let UiChatItem::UserText {
                id: item_id,
                delivery: current,
                ..
            } = item
                && item_id == id
                && *current != delivery
            {
                *current = delivery;
                return true;
            }
        }
        false
    }

    pub(super) fn advance_user_delivery(
        &mut self,
        from: UserMessageDelivery,
        to: UserMessageDelivery,
    ) -> bool {
        let mut changed = false;
        for item in &mut self.items {
            if let UiChatItem::UserText { delivery, .. } = item
                && *delivery == from
            {
                *delivery = to;
                changed = true;
            }
        }
        changed
    }
}
