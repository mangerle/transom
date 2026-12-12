//! AI 消息流单一数据源模型（纯 Rust 状态，零 GPUI 依赖）。
//!
//! 设计原理（Why）：
//! - 将消息条目列表（`items`）、工具调用索引（`tool_card_indices`）、卡片展开集合
//!   （`expanded_cards`）、分组版本（`group_revision`）与渲染窗口大小
//!   （`render_window_blocks`）集中收口在 [`MessageStreamModel`] 中，由
//!   [`crate::app::ai::message_stream::MessageStreamView`] 唯一持有；
//! - 工具卡片增量更新通过 `call_id -> item_index` 索引定位，避免每个流式进度事件
//!   都倒序扫描整条消息流；索引只在结构性增删时重建，查询路径保持常数复杂度。
//! - 父视图 [`crate::app::ai::view::AiAssistantView`] 不再保存第二份 `items`，彻底消除
//!   每次状态同步时的整表 `items.clone()` 与流式期间的双份更新漂移。

use std::collections::{HashMap, HashSet};

use transom_core::{AiAppEvent, AiToolCardDto};

use super::super::markdown_blocks::StreamingMarkdownCache;
use super::super::state_types::UiChatItem;

/// 默认消息流末尾展示窗口块数。
///
/// 长会话的滚动容器会参与整个可见子树的布局与绘制，窗口过大会让每次状态变化
/// 都重新遍历上百个历史块。48 个展示块通常覆盖十几到二十多轮交流，更早内容
/// 通过“加载更早消息”显式展开，以换取稳定的交互帧率。
pub(in crate::app::ai) const DEFAULT_RENDER_WINDOW_BLOCKS: usize = 32;

/// 流式运行期间进一步缩短可见窗口。
///
/// 只要末尾 Spinner 或文本增量持续触发绘制，整个窗口每帧都会重新呈现；此时保留
/// 16 个展示块通常足以覆盖当前任务与最近几轮上下文，可将单帧成本压到 60 FPS 预算内。
pub(in crate::app::ai) const STREAMING_RENDER_WINDOW_BLOCKS: usize = 16;

/// AI 消息流单一数据源模型。
#[derive(Debug)]
pub(in crate::app::ai) struct MessageStreamModel {
    items: Vec<UiChatItem>,
    tool_card_indices: HashMap<String, usize>,
    expanded_cards: HashSet<String>,
    group_revision: u64,
    render_window_blocks: usize,
}

impl Default for MessageStreamModel {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            tool_card_indices: HashMap::new(),
            expanded_cards: HashSet::new(),
            group_revision: 0,
            render_window_blocks: DEFAULT_RENDER_WINDOW_BLOCKS,
        }
    }
}

impl MessageStreamModel {
    /// 返回全部消息条目切片。
    pub(in crate::app::ai) fn items(&self) -> &[UiChatItem] {
        &self.items
    }

    /// 返回当前消息条目总数。
    pub(in crate::app::ai) fn item_count(&self) -> usize {
        self.items.len()
    }

    /// 消息流是否为空。
    pub(in crate::app::ai) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 返回已展开卡片 ID 集合。
    pub(in crate::app::ai) fn expanded_cards(&self) -> &HashSet<String> {
        &self.expanded_cards
    }

    /// 返回当前分组结构版本号。
    pub(in crate::app::ai) fn group_revision(&self) -> u64 {
        self.group_revision
    }

    /// 返回当前末尾展示窗口块数上限。
    pub(in crate::app::ai) fn render_window_blocks(&self) -> usize {
        self.render_window_blocks
    }

    /// 返回最后一条已完成回复的 `(id, text)`（若存在且非流式）。
    pub(in crate::app::ai) fn last_completed_assistant(&self) -> Option<(&str, &str)> {
        match self.items.last()? {
            UiChatItem::AssistantText {
                id,
                text,
                streaming: false,
                ..
            } => Some((id.as_str(), text.as_str())),
            _ => None,
        }
    }

    /// 返回最后一条助手消息的 ID（无论是否流式）。
    pub(in crate::app::ai) fn last_assistant_id(&self) -> Option<&str> {
        match self.items.last()? {
            UiChatItem::AssistantText { id, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    /// 清空全部消息流并重置窗口与分组版本。
    pub(in crate::app::ai) fn clear(&mut self) {
        self.items.clear();
        self.tool_card_indices.clear();
        self.expanded_cards.clear();
        self.group_revision = self.group_revision.wrapping_add(1);
        self.render_window_blocks = DEFAULT_RENDER_WINDOW_BLOCKS;
    }

    /// 用历史会话条目整表替换当前消息流并重置窗口。
    pub(in crate::app::ai) fn replace_items(&mut self, items: Vec<UiChatItem>) {
        self.items = items;
        self.rebuild_tool_card_indices();
        self.expanded_cards.clear();
        self.group_revision = self.group_revision.wrapping_add(1);
        self.render_window_blocks = DEFAULT_RENDER_WINDOW_BLOCKS;
    }

    /// 追加单条消息条目。
    pub(in crate::app::ai) fn push_item(&mut self, item: UiChatItem) {
        self.items.push(item);
        self.index_last_tool_card();
    }

    /// 按消息 ID 删除条目。
    pub(in crate::app::ai) fn remove_item_by_id(&mut self, target_id: &str) {
        self.items.retain(|item| match item {
            UiChatItem::UserText { id, .. }
            | UiChatItem::Reasoning { id, .. }
            | UiChatItem::AssistantText { id, .. }
            | UiChatItem::ToolCard { id, .. }
            | UiChatItem::AuditNotice { id, .. } => id != target_id,
        });
        self.rebuild_tool_card_indices();
    }

    /// 切换指定卡片或输出块的展开/折叠状态。
    pub(in crate::app::ai) fn toggle_expanded(&mut self, id: String) {
        if !self.expanded_cards.remove(&id) {
            self.expanded_cards.insert(id);
        }
    }

    /// 向上扩充历史消息可见块窗口。
    pub(in crate::app::ai) fn expand_older_window(&mut self, step: usize) {
        self.render_window_blocks = self.render_window_blocks.saturating_add(step);
    }

    /// 原地追加流式思考或正文增量。
    pub(in crate::app::ai) fn apply_streaming_delta(&mut self, is_reasoning: bool, delta: &str) {
        if is_reasoning {
            if let Some(UiChatItem::Reasoning {
                text,
                streaming: true,
                ..
            }) = self.items.last_mut()
            {
                text.push_str(delta);
            } else {
                self.items.push(UiChatItem::Reasoning {
                    id: format!("stream-r-{}", self.items.len()),
                    text: delta.to_owned(),
                    streaming: true,
                });
            }
            return;
        }

        if let Some(UiChatItem::Reasoning { streaming, .. }) = self.items.last_mut() {
            *streaming = false;
        }
        if let Some(UiChatItem::AssistantText {
            text,
            streaming: true,
            ..
        }) = self.items.last_mut()
        {
            text.push_str(delta);
        } else {
            self.items.push(UiChatItem::AssistantText {
                id: format!("stream-t-{}", self.items.len()),
                text: delta.to_owned(),
                model: None,
                tokens_per_sec: None,
                streaming: true,
                // 流式解析缓存由末尾独立视图负责，父模型只保留原文，避免每帧重复解析。
                cached_segments: None,
            });
        }
    }

    /// 将控制平面通知的事件路由到消息流模型原地更新。
    pub(in crate::app::ai) fn apply_app_event(
        &mut self,
        event: &AiAppEvent,
        active_model_name: Option<String>,
        is_current_conversation: bool,
    ) {
        match event {
            AiAppEvent::RunStarted {
                run_id,
                user_entry_id,
                ..
            } => {
                if !user_entry_id.trim().is_empty() {
                    let temp_id = format!("local-u-{run_id}");
                    for item in &mut self.items {
                        if let UiChatItem::UserText { id, .. } = item
                            && *id == temp_id
                        {
                            *id = user_entry_id.clone();
                        }
                    }
                }
            }
            AiAppEvent::ReasoningDelta { delta, .. } => {
                self.apply_streaming_delta(true, delta);
            }
            AiAppEvent::TextDelta { delta, .. } => {
                self.apply_streaming_delta(false, delta);
            }
            AiAppEvent::TurnEnd {
                reasoning,
                text,
                tokens_per_sec,
                ..
            } => {
                self.group_revision = self.group_revision.wrapping_add(1);
                self.finalize_turn(reasoning, text, active_model_name, *tokens_per_sec);
            }
            AiAppEvent::ToolCard(dto) => {
                self.push_tool_card(dto);
            }
            AiAppEvent::RunFinished { .. } if is_current_conversation => {
                self.finish_running_items();
            }
            _ => {}
        }
    }

    fn finalize_turn(
        &mut self,
        reasoning: &str,
        text: &str,
        model_name: Option<String>,
        tokens_per_sec: Option<f32>,
    ) {
        while matches!(
            self.items.last(),
            Some(
                UiChatItem::Reasoning {
                    streaming: true,
                    ..
                } | UiChatItem::AssistantText {
                    streaming: true,
                    ..
                }
            )
        ) {
            self.items.pop();
        }
        if !reasoning.trim().is_empty() {
            self.items.push(UiChatItem::Reasoning {
                id: format!("turn-r-{}", self.items.len()),
                text: reasoning.to_owned(),
                streaming: false,
            });
        }
        if !text.trim().is_empty() {
            let cached_segments = Some(StreamingMarkdownCache::from_complete(text));
            self.items.push(UiChatItem::AssistantText {
                id: format!("turn-t-{}", self.items.len()),
                text: text.to_owned(),
                model: model_name,
                tokens_per_sec,
                streaming: false,
                cached_segments,
            });
        }
    }

    fn push_tool_card(&mut self, dto: &AiToolCardDto) {
        if !dto.call_id.is_empty()
            && let Some(index) = self.tool_card_index(&dto.call_id)
            && let Some(UiChatItem::ToolCard {
                running,
                tool_name,
                host_label,
                risk_label,
                summary,
                output,
                ok,
                duration_ms,
                diff_preview,
                revert_target_path,
                revert_backup_path,
                ..
            }) = self.items.get_mut(index)
        {
            *running = dto.running;
            *tool_name = dto.tool_name.clone();
            *host_label = dto.host_label.clone();
            *risk_label = dto.risk_label.clone();
            *summary = dto.summary.clone();
            *output = dto.output.clone();
            *ok = dto.ok;
            *duration_ms = dto.duration_ms;
            *diff_preview = dto.diff_preview.clone();
            *revert_target_path = dto.revert_target_path.clone();
            *revert_backup_path = dto.revert_backup_path.clone();
            return;
        }

        self.items.push(UiChatItem::ToolCard {
            id: format!("tool-{}", self.items.len()),
            call_id: dto.call_id.clone(),
            running: dto.running,
            tool_name: dto.tool_name.clone(),
            host_label: dto.host_label.clone(),
            risk_label: dto.risk_label.clone(),
            summary: dto.summary.clone(),
            output: dto.output.clone(),
            ok: dto.ok,
            duration_ms: dto.duration_ms,
            diff_preview: dto.diff_preview.clone(),
            revert_target_path: dto.revert_target_path.clone(),
            revert_backup_path: dto.revert_backup_path.clone(),
        });
        self.index_last_tool_card();
    }

    fn tool_card_index(&mut self, call_id: &str) -> Option<usize> {
        let index = self.tool_card_indices.get(call_id).copied()?;
        let valid = matches!(
            self.items.get(index),
            Some(UiChatItem::ToolCard { call_id: indexed_id, .. }) if indexed_id == call_id
        );
        if valid {
            return Some(index);
        }

        self.rebuild_tool_card_indices();
        self.tool_card_indices.get(call_id).copied()
    }

    fn index_last_tool_card(&mut self) {
        let Some(UiChatItem::ToolCard { call_id, .. }) = self.items.last() else {
            return;
        };
        if call_id.is_empty() {
            return;
        }
        let index = self.items.len().saturating_sub(1);
        self.tool_card_indices.insert(call_id.clone(), index);
    }

    fn rebuild_tool_card_indices(&mut self) {
        self.tool_card_indices.clear();
        self.tool_card_indices.reserve(self.items.len());
        for (index, item) in self.items.iter().enumerate() {
            if let UiChatItem::ToolCard { call_id, .. } = item
                && !call_id.is_empty()
            {
                self.tool_card_indices.insert(call_id.clone(), index);
            }
        }
    }

    fn finish_running_items(&mut self) {
        for item in &mut self.items {
            match item {
                UiChatItem::Reasoning { streaming, .. } => {
                    *streaming = false;
                }
                UiChatItem::AssistantText {
                    text,
                    streaming,
                    cached_segments,
                    ..
                } => {
                    *streaming = false;
                    if let Some(cache) = cached_segments {
                        cache.update(text);
                    } else {
                        *cached_segments = Some(StreamingMarkdownCache::from_complete(text));
                    }
                }
                UiChatItem::ToolCard { running, .. } => {
                    *running = false;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use transom_core::AiToolCardDto;

    use super::MessageStreamModel;
    use crate::ai::state_types::UiChatItem;

    fn tool_card_dto(call_id: &str, output: &str) -> AiToolCardDto {
        AiToolCardDto {
            conversation_id: "c1".to_owned(),
            run_id: String::new(),
            call_id: call_id.to_owned(),
            running: true,
            tool_name: "remote_exec".to_owned(),
            host_label: "web-01".to_owned(),
            risk_label: "只读".to_owned(),
            summary: "uptime".to_owned(),
            output: output.to_owned(),
            ok: true,
            duration_ms: 300,
            diff_preview: None,
            revert_target_path: None,
            revert_backup_path: None,
        }
    }

    #[test]
    fn tool_card_index_is_rebuilt_after_structural_removal() {
        let mut stream = MessageStreamModel::default();
        stream.push_item(UiChatItem::UserText {
            id: "user-1".to_owned(),
            text: "历史问题".to_owned(),
            images: Vec::new(),
            timestamp: None,
        });
        let first = tool_card_dto("call-1", "旧输出");
        stream.push_tool_card(&first);
        stream.push_item(UiChatItem::AuditNotice {
            id: "audit-1".to_owned(),
            approved: true,
            label: "审批通过".to_owned(),
            host_label: "web-01".to_owned(),
        });

        stream.remove_item_by_id("user-1");
        stream.push_tool_card(&tool_card_dto("call-1", "新输出"));

        assert_eq!(stream.tool_card_indices.get("call-1"), Some(&0));
        assert!(matches!(
            stream.items().first(),
            Some(UiChatItem::ToolCard { output, .. }) if output == "新输出"
        ));
        assert_eq!(
            stream
                .items()
                .iter()
                .filter(|item| matches!(item, UiChatItem::ToolCard { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn streaming_assistant_text_does_not_duplicate_markdown_cache_work() {
        let mut stream = MessageStreamModel::default();
        stream.apply_streaming_delta(false, "正在输出");

        match stream.items().last() {
            Some(UiChatItem::AssistantText {
                cached_segments,
                streaming,
                ..
            }) => {
                assert!(*streaming);
                assert!(cached_segments.is_none());
            }
            _ => panic!("期望为流式 AssistantText"),
        }
    }
}
