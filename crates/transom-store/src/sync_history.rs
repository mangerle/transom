//! 云同步历史数据契约与仓储抽象。

use serde::{Deserialize, Serialize};
use transom_core::{SyncOperation, SyncTrigger};

/// 历史读取与保留的上限。
pub const MAX_SYNC_HISTORY_ENTRIES: usize = 200;

/// 云同步历史条目状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncHistoryStatus {
    Idle,
    Success,
    Failed,
    Conflict,
    Running,
}

/// 可持久化的云同步活动记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncHistoryEntry {
    pub id: String,
    pub at_ms: i64,
    pub operation: SyncOperation,
    pub trigger: SyncTrigger,
    pub status: SyncHistoryStatus,
    pub provider: String,
    pub duration_ms: u64,
    pub sessions: usize,
    pub folders: usize,
    pub bytes: u64,
    pub message: String,
}

/// 云同步历史仓储抽象：支持多后端替换与测试 Mock。
pub trait SyncHistoryRepository: Send + Sync {
    /// 读取并解析最近的历史记录（按时间倒序）。
    fn load(&self) -> Vec<SyncHistoryEntry>;
    /// 异步入队追加一条历史记录。
    fn append(&self, entry: SyncHistoryEntry);
    /// 清空全部云同步历史记录。
    fn clear(&self);
    /// 排空后台写队列并等待写线程安全退出。
    fn shutdown(&self);
}
