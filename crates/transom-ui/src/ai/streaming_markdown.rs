//! 流式 Markdown 块级子视图：已闭合段落与代码块各自独立 GPUI 实体，增量只更新变化的尾部块。
//!
//! 设计原理（Why）：
//! - [`StreamingMarkdownCache`] 已在解析层复用已闭合分段，但若渲染层仍把整条流式正文拼成
//!   同一棵元素树，每个 `TextDelta` 仍会重建所有段落与代码卡片；
//! - 将每个 `MarkdownSegment` 托管为独立 [`MarkdownSegmentView`] 实体后，未变化的段落/代码块
//!   不重新布局与绘制，高频增量仅通知尾部未闭合块自身重绘；
//! - 块列表结构（新增/截断分段）变化时才通知容器重绘，进一步减少无关元素树重建。

use gpui_kit::base::v_flex;
use gpui_kit::*;

use super::markdown_blocks::{
    CodeBlockCallbacks, MarkdownRenderParams, MarkdownSegment, render_markdown_segment,
};
use crate::palette::Palette;
use crate::theme::tokens::space;

/// 分段差异计划：`structure_changed` 表示块数量增删，`changed` 为需要更新的块下标。
#[derive(Debug, Default, PartialEq, Eq)]
struct SegmentDiff {
    structure_changed: bool,
    changed: Vec<usize>,
}

fn diff_segment_slots<T>(
    previous: &[T],
    next: &[MarkdownSegment],
    same: impl Fn(&T, &MarkdownSegment) -> bool,
) -> SegmentDiff {
    let structure_changed = previous.len() != next.len();
    let capacity = next.len().saturating_sub(previous.len()).max(1);
    let mut changed = Vec::with_capacity(capacity);
    for (idx, seg) in next.iter().enumerate() {
        if !previous.get(idx).is_some_and(|old| same(old, seg)) {
            changed.push(idx);
        }
    }
    SegmentDiff {
        structure_changed,
        changed,
    }
}

/// 单个流式 Markdown 分段的独立渲染实体。
struct MarkdownSegmentView {
    msg_id: String,
    index: usize,
    segment: MarkdownSegment,
    copied_key: Option<String>,
    has_active_terminal: bool,
    callbacks: CodeBlockCallbacks,
}

impl MarkdownSegmentView {
    fn new(
        msg_id: String,
        index: usize,
        segment: MarkdownSegment,
        copied_key: Option<String>,
        has_active_terminal: bool,
        callbacks: CodeBlockCallbacks,
    ) -> Self {
        Self {
            msg_id,
            index,
            segment,
            copied_key,
            has_active_terminal,
            callbacks,
        }
    }

    fn sync_meta(
        &mut self,
        copied_key: Option<String>,
        has_active_terminal: bool,
        callbacks: CodeBlockCallbacks,
        cx: &mut Context<Self>,
    ) {
        let changed =
            self.copied_key != copied_key || self.has_active_terminal != has_active_terminal;
        self.copied_key = copied_key;
        self.has_active_terminal = has_active_terminal;
        self.callbacks = callbacks;
        if changed {
            cx.notify();
        }
    }

    fn set_segment(&mut self, segment: MarkdownSegment, cx: &mut Context<Self>) {
        if self.segment != segment {
            self.segment = segment;
            cx.notify();
        }
    }
}

impl Render for MarkdownSegmentView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::from(cx);
        let params = MarkdownRenderParams {
            msg_id: &self.msg_id,
            text: "",
            cached_segments: None,
            copied_key: self.copied_key.as_deref(),
            has_active_terminal: self.has_active_terminal,
            p: &p,
            callbacks: &self.callbacks,
        };
        render_markdown_segment(&params, self.index, &self.segment)
    }
}

struct BlockSlot {
    segment: MarkdownSegment,
    view: Entity<MarkdownSegmentView>,
}

/// 流式助手回复正文的块级容器实体。
pub(in crate::app::ai) struct StreamingMarkdownView {
    msg_id: String,
    copied_key: Option<String>,
    has_active_terminal: bool,
    callbacks: Option<CodeBlockCallbacks>,
    blocks: Vec<BlockSlot>,
}

impl StreamingMarkdownView {
    pub(in crate::app::ai) fn new() -> Self {
        Self {
            msg_id: String::new(),
            copied_key: None,
            has_active_terminal: false,
            callbacks: None,
            blocks: Vec::new(),
        }
    }

    /// 同步消息标识、分段集合与复制/终端上下文元数据。
    pub(in crate::app::ai) fn sync(
        &mut self,
        msg_id: String,
        segments: &[MarkdownSegment],
        copied_key: Option<String>,
        has_active_terminal: bool,
        callbacks: CodeBlockCallbacks,
        cx: &mut Context<Self>,
    ) {
        let id_changed = self.msg_id != msg_id;
        if id_changed {
            self.msg_id = msg_id;
            self.blocks.clear();
        }
        let meta_changed = id_changed
            || self.copied_key != copied_key
            || self.has_active_terminal != has_active_terminal;
        self.copied_key = copied_key;
        self.has_active_terminal = has_active_terminal;
        self.callbacks = Some(callbacks.clone());
        let diff = diff_segment_slots(&self.blocks, segments, |slot, seg| &slot.segment == seg);
        self.apply_diff(segments, diff, &callbacks, meta_changed || id_changed, cx);
        if id_changed {
            cx.notify();
        }
    }

    /// 仅按最新分段增量更新变化的块；块数量未变化时不通知容器重绘。
    pub(in crate::app::ai) fn update_segments(
        &mut self,
        segments: &[MarkdownSegment],
        cx: &mut Context<Self>,
    ) {
        let Some(callbacks) = self.callbacks.clone() else {
            return;
        };
        let diff = diff_segment_slots(&self.blocks, segments, |slot, seg| &slot.segment == seg);
        self.apply_diff(segments, diff, &callbacks, false, cx);
    }

    fn apply_diff(
        &mut self,
        segments: &[MarkdownSegment],
        diff: SegmentDiff,
        callbacks: &CodeBlockCallbacks,
        meta_changed: bool,
        cx: &mut Context<Self>,
    ) {
        let msg_id = self.msg_id.clone();
        let copied_key = self.copied_key.clone();
        let has_active_terminal = self.has_active_terminal;
        for idx in diff.changed {
            let seg = segments[idx].clone();
            if idx < self.blocks.len() {
                let slot = &mut self.blocks[idx];
                slot.segment = seg.clone();
                slot.view.update(cx, |view, cx| view.set_segment(seg, cx));
            } else {
                let view = cx.new(|_| {
                    MarkdownSegmentView::new(
                        msg_id.clone(),
                        idx,
                        seg.clone(),
                        copied_key.clone(),
                        has_active_terminal,
                        callbacks.clone(),
                    )
                });
                self.blocks.push(BlockSlot { segment: seg, view });
            }
        }
        if self.blocks.len() > segments.len() {
            self.blocks.truncate(segments.len());
        }
        if meta_changed {
            for slot in &self.blocks {
                let callbacks = callbacks.clone();
                let copied_key = copied_key.clone();
                slot.view.update(cx, |view, cx| {
                    view.sync_meta(copied_key, has_active_terminal, callbacks, cx);
                });
            }
        }
        if diff.structure_changed {
            cx.notify();
        }
    }

    /// 分页等共享状态变化时通知所有块视图重新读取状态绘制。
    pub(in crate::app::ai) fn notify_blocks(&mut self, cx: &mut Context<Self>) {
        for slot in &self.blocks {
            slot.view.update(cx, |_, cx| cx.notify());
        }
    }

    /// 清空全部块并释放实体引用。
    pub(in crate::app::ai) fn clear(&mut self, cx: &mut Context<Self>) {
        if self.blocks.is_empty() {
            return;
        }
        self.blocks.clear();
        self.msg_id.clear();
        self.copied_key = None;
        self.has_active_terminal = false;
        self.callbacks = None;
        cx.notify();
    }
}

impl Render for StreamingMarkdownView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap(rems(space::SM))
            .children(self.blocks.iter().map(|slot| slot.view.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::{SegmentDiff, diff_segment_slots};
    use crate::app::ai::markdown_blocks::MarkdownSegment;

    fn prose(text: &str) -> MarkdownSegment {
        MarkdownSegment::Prose(text.to_owned())
    }

    #[test]
    fn diff_only_marks_changed_and_appended_segments() {
        let previous = vec![prose("a"), prose("b")];
        let next = vec![prose("a"), prose("b2"), prose("c")];
        let diff = diff_segment_slots(&previous, &next, |old, seg| old == seg);
        assert_eq!(
            diff,
            SegmentDiff {
                structure_changed: true,
                changed: vec![1, 2],
            }
        );
    }

    #[test]
    fn diff_detects_truncate_without_touching_retained_prefix() {
        let previous = vec![prose("a"), prose("b")];
        let next = vec![prose("a")];
        let diff = diff_segment_slots(&previous, &next, |old, seg| old == seg);
        assert_eq!(
            diff,
            SegmentDiff {
                structure_changed: true,
                changed: Vec::new(),
            }
        );
    }

    #[test]
    fn diff_unchanged_segments_is_empty_plan() {
        let previous = vec![prose("a"), prose("b")];
        let next = vec![prose("a"), prose("b")];
        let diff = diff_segment_slots(&previous, &next, |old, seg| old == seg);
        assert_eq!(diff, SegmentDiff::default());
    }
}
