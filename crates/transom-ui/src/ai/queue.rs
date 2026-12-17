//! 运行中后续消息队列与投递确认数据模型（纯状态，便于单元测试）。

use super::attachments::ComposerAttachment;

/// 本机最多保留的待发送/失败草稿消息数量。
pub(in crate::app::ai) const MAX_LOCAL_QUEUED_ITEMS: usize = 8;

/// 单条队列消息的本地状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app::ai) enum QueueItemStatus {
    /// 等待上一轮运行结束。
    WaitingTurn,
    /// 命令通道拒收或节点未确认接收，已保留草稿等待用户明确重试。
    SendFailed { reason: String },
}

/// 队列中等待发送的单条消息载荷（含附件）。
#[derive(Clone, Debug)]
pub(in crate::app::ai) struct QueuedPrompt {
    pub(in crate::app::ai) id: String,
    pub(in crate::app::ai) prompt: String,
    pub(in crate::app::ai) attachments: Vec<ComposerAttachment>,
    pub(in crate::app::ai) status: QueueItemStatus,
}

impl QueuedPrompt {
    /// 创建等待上一轮结束的队列项。
    pub(in crate::app::ai) fn waiting(
        prompt: String,
        attachments: Vec<ComposerAttachment>,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            prompt,
            attachments,
            status: QueueItemStatus::WaitingTurn,
        }
    }

    /// 是否仍等待自动出队。
    pub(in crate::app::ai) fn is_waiting(&self) -> bool {
        matches!(self.status, QueueItemStatus::WaitingTurn)
    }
}

/// 已提交但尚未收到节点启动确认的在途投递记录。
#[derive(Clone, Debug)]
pub(in crate::app::ai) struct PendingPromptDelivery {
    /// 原始草稿（提示词与附件），在投递失败或未知时用于恢复。
    pub(in crate::app::ai) draft: QueuedPrompt,
    /// 本地乐观用户消息 ID。
    pub(in crate::app::ai) local_item_id: String,
    /// 超过确认时限仍未收到 RunStarted。
    pub(in crate::app::ai) ack_timed_out: bool,
    /// 最近一次核对的请求 ID。
    pub(in crate::app::ai) probe_request_id: Option<String>,
    /// 最近一次节点核对结果：`Some(true)` 表示节点存在活动运行。
    pub(in crate::app::ai) last_probe_active: Option<bool>,
}

/// 查找队列中第一条仍等待自动发送的消息下标。
pub(in crate::app::ai) fn next_waiting_queue_index(items: &[QueuedPrompt]) -> Option<usize> {
    items.iter().position(QueuedPrompt::is_waiting)
}

/// 将指定等待态队列项上移一位；到顶或来源不是等待态时返回 `false`。
pub(in crate::app::ai) fn move_queue_item_up(items: &mut [QueuedPrompt], id: &str) -> bool {
    let Some(index) = items.iter().position(|item| item.id == id) else {
        return false;
    };
    if index == 0 || !items[index].is_waiting() {
        return false;
    }
    items.swap(index, index - 1);
    true
}

/// 将指定等待态队列项下移一位；到底或来源不是等待态时返回 `false`。
pub(in crate::app::ai) fn move_queue_item_down(items: &mut [QueuedPrompt], id: &str) -> bool {
    let Some(index) = items.iter().position(|item| item.id == id) else {
        return false;
    };
    if index + 1 >= items.len() || !items[index].is_waiting() {
        return false;
    }
    items.swap(index, index + 1);
    true
}

#[cfg(test)]
mod tests {
    use super::{
        QueueItemStatus, QueuedPrompt, move_queue_item_down, move_queue_item_up,
        next_waiting_queue_index,
    };

    fn item(id: &str, waiting: bool) -> QueuedPrompt {
        let mut prompt = QueuedPrompt::waiting(format!("prompt-{id}"), Vec::new());
        prompt.id = id.to_owned();
        if !waiting {
            prompt.status = QueueItemStatus::SendFailed {
                reason: "失败".to_owned(),
            };
        }
        prompt
    }

    #[test]
    fn priority_moves_waiting_items_and_skips_failed_drafts() {
        let mut items = vec![item("a", true), item("b", false), item("c", true)];
        assert!(move_queue_item_up(&mut items, "c"));
        assert_eq!(items[1].id, "c");
        assert!(move_queue_item_down(&mut items, "c"));
        assert_eq!(items[2].id, "c");
        assert!(!move_queue_item_up(&mut items, "b"));
        assert!(!move_queue_item_down(&mut items, "c"));
    }

    #[test]
    fn next_waiting_skips_failed_drafts() {
        let items = vec![item("failed", false), item("waiting", true)];
        assert_eq!(next_waiting_queue_index(&items), Some(1));
        assert_eq!(next_waiting_queue_index(&[]), None);
    }

    #[test]
    fn queued_prompts_get_independent_ids_and_keep_attachments() {
        let first = QueuedPrompt::waiting("第一条".to_owned(), Vec::new());
        let second = QueuedPrompt::waiting("第二条".to_owned(), Vec::new());
        assert_ne!(first.id, second.id);
        assert_eq!(first.status, QueueItemStatus::WaitingTurn);
        assert!(first.attachments.is_empty());
        assert_eq!(crate::app::ai::queue::MAX_LOCAL_QUEUED_ITEMS, 8);
    }
}
