//! AI 消息流单一数据源模型（纯 Rust 状态，零 GPUI 依赖）。
//!
//! 设计原理（Why）：
//! - 将消息条目列表（`items`）、工具调用索引（`tool_card_indices`）、卡片展开集合
//!   （`expanded_cards`）与分组版本（`group_revision`）集中收口在 [`MessageStreamModel`] 中，由
//!   [`crate::app::ai::message_stream::MessageStreamView`] 唯一持有；
//! - 工具卡片增量更新通过 `call_id -> item_index` 索引定位，避免每个流式进度事件
//!   都倒序扫描整条消息流；索引只在结构性增删时重建，查询路径保持常数复杂度。
//! - 父视图 [`crate::app::ai::view::AiAssistantView`] 不再保存第二份 `items`，彻底消除
//!   每次状态同步时的整表 `items.clone()` 与流式期间的双份更新漂移。

use std::collections::{HashMap, HashSet};

use transom_core::{AiAppEvent, AiRunStage, AiRunState, AiToolCardDto};

use super::super::markdown_blocks::StreamingMarkdownCache;
use super::super::state_types::{UiChatItem, UserMessageDelivery};

#[path = "stream_delivery.rs"]
mod stream_delivery;
#[path = "stream_ops.rs"]
mod stream_ops;

/// AI 消息流单一数据源模型。
#[derive(Debug, Default)]
pub(in crate::app::ai) struct MessageStreamModel {
    items: Vec<UiChatItem>,
    tool_card_indices: HashMap<String, usize>,
    expanded_cards: HashSet<String>,
    group_revision: u64,
    active_run_id: Option<String>,
    segment_seq: u64,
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
        self.active_run_id = None;
        self.segment_seq = 0;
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

    /// 原地追加流式思考或正文增量；返回本次是否清除了用户消息瞬态状态。
    pub(in crate::app::ai) fn apply_streaming_delta(
        &mut self,
        is_reasoning: bool,
        delta: &str,
    ) -> bool {
        let delivery_cleared = self.clear_transient_user_delivery();
        let run_key = self.active_run_id.as_deref().unwrap_or("live");
        let seq = self.segment_seq;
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
                    id: format!("stream-{run_key}-{seq}-r"),
                    text: delta.to_owned(),
                    streaming: true,
                });
            }
            return delivery_cleared;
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
                id: format!("stream-{run_key}-{seq}-t"),
                text: delta.to_owned(),
                model: None,
                tokens_per_sec: None,
                streaming: true,
                // 流式解析缓存由末尾独立视图负责，父模型只保留原文，避免每帧重复解析。
                cached_segments: None,
            });
        }
        delivery_cleared
    }

    /// 将控制平面通知的事件路由到消息流模型原地更新。
    pub(in crate::app::ai) fn apply_app_event(
        &mut self,
        event: &AiAppEvent,
        active_model_name: Option<String>,
        is_current_conversation: bool,
    ) {
        if matches!(
            event,
            AiAppEvent::TurnEnd { .. } | AiAppEvent::ToolCard(_) | AiAppEvent::RunFinished { .. }
        ) {
            self.clear_transient_user_delivery();
        }
        match event {
            AiAppEvent::RunStarted {
                run_id,
                user_entry_id,
                ..
            } => {
                self.active_run_id = Some(run_id.clone());
                self.segment_seq = 0;
                let temp_id = format!("local-u-{run_id}");
                let durable_id = (!user_entry_id.trim().is_empty()).then_some(user_entry_id);
                for item in &mut self.items {
                    if let UiChatItem::UserText { id, delivery, .. } = item
                        && *id == temp_id
                    {
                        if let Some(new_id) = durable_id {
                            *id = new_id.clone();
                        }
                        *delivery = UserMessageDelivery::Accepted;
                    }
                }
            }
            AiAppEvent::RunStateChanged {
                state: AiRunState::Running,
                ..
            } => {
                self.advance_user_delivery(
                    UserMessageDelivery::Accepted,
                    UserMessageDelivery::Running,
                );
            }
            AiAppEvent::StageChanged { stage, .. }
                if !matches!(
                    stage,
                    AiRunStage::PreparingContext
                        | AiRunStage::StartingAcpAgent
                        | AiRunStage::RestoringAcpSession
                ) =>
            {
                self.advance_user_delivery(
                    UserMessageDelivery::Accepted,
                    UserMessageDelivery::Running,
                );
            }
            AiAppEvent::ReasoningDelta { run_id, delta, .. } => {
                if self
                    .active_run_id
                    .as_deref()
                    .is_none_or(|active| active != run_id)
                {
                    self.active_run_id = Some(run_id.clone());
                    self.segment_seq = 0;
                }
                self.apply_streaming_delta(true, delta);
            }
            AiAppEvent::TextDelta { run_id, delta, .. } => {
                if self
                    .active_run_id
                    .as_deref()
                    .is_none_or(|active| active != run_id)
                {
                    self.active_run_id = Some(run_id.clone());
                    self.segment_seq = 0;
                }
                self.apply_streaming_delta(false, delta);
            }
            AiAppEvent::TurnEnd {
                reasoning,
                text,
                reasoning_entry_id,
                text_entry_id,
                tokens_per_sec,
                ..
            } => {
                self.group_revision = self.group_revision.wrapping_add(1);
                self.finalize_turn(
                    reasoning,
                    text,
                    active_model_name,
                    *tokens_per_sec,
                    reasoning_entry_id.clone(),
                    text_entry_id.clone(),
                );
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
        reasoning_entry_id: Option<String>,
        text_entry_id: Option<String>,
    ) {
        let run_key = self.active_run_id.as_deref().unwrap_or("live").to_owned();
        let seq = self.segment_seq;
        let streaming_prefix = format!("stream-{run_key}-{seq}-");
        while let Some(item) = self.items.last() {
            let is_current_stream = match item {
                UiChatItem::Reasoning { id, .. } | UiChatItem::AssistantText { id, .. } => {
                    id.starts_with(&streaming_prefix)
                }
                _ => false,
            };
            if is_current_stream {
                self.items.pop();
            } else {
                break;
            }
        }
        let durable_or_fallback = |entry_id: Option<String>, kind: &str| {
            entry_id
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| format!("turn-{run_key}-{seq}-{kind}"))
        };
        if !reasoning.trim().is_empty() {
            self.items.push(UiChatItem::Reasoning {
                id: durable_or_fallback(reasoning_entry_id, "r"),
                text: reasoning.to_owned(),
                streaming: false,
            });
        }
        if !text.trim().is_empty() {
            let cached_segments = Some(StreamingMarkdownCache::from_complete(text));
            self.items.push(UiChatItem::AssistantText {
                id: durable_or_fallback(text_entry_id, "t"),
                text: text.to_owned(),
                model: model_name,
                tokens_per_sec,
                streaming: false,
                cached_segments,
            });
        }
        self.segment_seq = self.segment_seq.wrapping_add(1);
    }

    fn push_tool_card(&mut self, dto: &AiToolCardDto) {
        let entry_id = dto.entry_id.clone().filter(|id| !id.trim().is_empty());
        if !dto.call_id.is_empty()
            && let Some(index) = self.tool_card_index(&dto.call_id)
        {
            let mut previous_id = None;
            if let Some(UiChatItem::ToolCard {
                id,
                goal_id,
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
                if let Some(new_id) = entry_id.as_ref()
                    && id != new_id
                {
                    previous_id = Some(std::mem::replace(id, new_id.clone()));
                }
                *goal_id = dto.goal_id.clone();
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
            }
            if let (Some(old_id), Some(new_id)) = (previous_id, entry_id.as_deref()) {
                self.migrate_expanded_keys(&old_id, new_id);
            }
            return;
        }

        let item_id = entry_id.unwrap_or_else(|| {
            if dto.call_id.trim().is_empty() {
                let run_key = self.active_run_id.as_deref().unwrap_or("live");
                format!("tool-{run_key}-{}-{}", self.segment_seq, self.items.len())
            } else {
                format!("tool-call-{}", dto.call_id)
            }
        });
        self.items.push(UiChatItem::ToolCard {
            id: item_id,
            call_id: dto.call_id.clone(),
            goal_id: dto.goal_id.clone(),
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
#[path = "stream_tests.rs"]
mod tests;
