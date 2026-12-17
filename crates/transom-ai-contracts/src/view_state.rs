//! 对话阅读位置与卡片展开状态的持久化契约。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// 单个对话的阅读位置与卡片展开状态快照。
///
/// 设计原理（Why）：
/// - 以展示块稳定 ID 与块内偏移作为主锚点，字体、行高或消息排版变化后仍可恢复到
///   同一阅读内容，而不是机械复用可能已经失效的像素滚动值；
/// - `scroll_offset_y` 保留为无锚点（旧数据、空会话或锚点块已被删除）时的像素回退；
/// - 展开集合持久化稳定卡片 ID，重新打开历史会话时保持原有的折叠/展开现状，避免
///   长对话每次重启都要重新展开关键工具输出。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationViewState {
    /// 已展开卡片、全量输出或工作组的稳定键集合。
    #[serde(default)]
    pub expanded_cards: HashSet<String>,
    /// 无锚点时的像素滚动偏移回退值。
    #[serde(default)]
    pub scroll_offset_y: f32,
    /// 是否已锁定自动跟随底部（用户向上阅读时为 true）。
    #[serde(default)]
    pub auto_scroll_locked: bool,
    /// 视口顶部所在展示块的稳定 ID。
    #[serde(default)]
    pub anchor_block_id: Option<String>,
    /// 展示块顶部到视口顶部的像素偏移（正值表示已滚动到块内部）。
    #[serde(default)]
    pub anchor_offset_y: f32,
}
