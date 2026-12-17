//! 虚拟布局与阅读锚点纯算法测试。

use std::collections::{HashMap, HashSet};

use gpui_kit::{Pixels, px};

use super::{
    ScrollAnchor, VirtualLayoutParams, compute_virtual_window, estimate_block_height,
    viewport_top_for_anchor,
};
use crate::app::ai::state::{UiChatItem, UserMessageDelivery};
use crate::app::ai::work_group::DisplayBlock;

fn user(id: &str, text: &str) -> UiChatItem {
    UiChatItem::UserText {
        id: id.to_owned(),
        text: text.to_owned(),
        images: Vec::new(),
        timestamp: None,
        delivery: UserMessageDelivery::None,
    }
}

fn assistant(id: &str, text: &str) -> UiChatItem {
    UiChatItem::AssistantText {
        id: id.to_owned(),
        text: text.to_owned(),
        model: None,
        tokens_per_sec: None,
        streaming: false,
        cached_segments: None,
    }
}

fn blocks(n: usize) -> Vec<DisplayBlock> {
    (0..n).map(DisplayBlock::Single).collect()
}

fn heights_for(items: &[UiChatItem], height: f32) -> HashMap<String, Pixels> {
    let mut heights = HashMap::new();
    for item in items {
        if let UiChatItem::UserText { id, .. } | UiChatItem::AssistantText { id, .. } = item {
            heights.insert(id.clone(), px(height));
        }
    }
    heights
}

fn window_for(
    items: &[UiChatItem],
    heights: &HashMap<String, Pixels>,
    viewport_top: Option<Pixels>,
    auto_follow: bool,
) -> super::VirtualWindow {
    let display_blocks = blocks(items.len());
    compute_virtual_window(VirtualLayoutParams {
        blocks: &display_blocks,
        items,
        heights,
        expanded_cards: &HashSet::new(),
        viewport_height: px(200.0),
        requested_viewport_top: viewport_top,
        auto_follow,
    })
}

#[test]
fn renders_only_viewport_range_and_spacers_cover_total_height() {
    let items: Vec<UiChatItem> = (0..20)
        .map(|idx| user(&format!("u{idx}"), "问题"))
        .collect();
    let heights = heights_for(&items, 100.0);
    let window = window_for(&items, &heights, Some(px(1000.0)), false);
    assert_eq!(window.start, 5);
    assert!(window.end < 20);
    let rendered_height: f32 = window.slots.iter().map(|slot| f32::from(slot.height)).sum();
    let covered = f32::from(window.top_spacer) + rendered_height + f32::from(window.bottom_spacer);
    assert!((covered - 2000.0).abs() < 0.01);
    assert_eq!(window.top_visible_block, Some(10));
}

#[test]
fn auto_follow_anchors_window_to_bottom() {
    let items: Vec<UiChatItem> = (0..10)
        .map(|idx| assistant(&format!("a{idx}"), "回复"))
        .collect();
    let heights = heights_for(&items, 80.0);
    let window = window_for(&items, &heights, None, true);
    assert_eq!(window.viewport_top, px(600.0));
    assert_eq!(window.bottom_spacer, px(0.0));
    assert_eq!(window.top_visible_block, Some(7));
}

#[test]
fn anchor_restore_keeps_block_offset_after_history_prepend() {
    let mut items = vec![user("u2", "当前问题"), assistant("a2", "当前回答")];
    let mut heights = heights_for(&items, 100.0);
    let anchor = ScrollAnchor {
        block_id: "a2".to_owned(),
        offset_y: px(25.0),
    };
    let display = blocks(items.len());
    let top_before = viewport_top_for_anchor(&display, &items, &heights, &HashSet::new(), &anchor);
    assert_eq!(top_before, Some(px(125.0)));

    items.insert(0, user("u1", "历史问题"));
    items.insert(1, assistant("a1", "历史回答"));
    heights.insert("u1".to_owned(), px(100.0));
    heights.insert("a1".to_owned(), px(100.0));
    let display = blocks(items.len());
    let top_after = viewport_top_for_anchor(&display, &items, &heights, &HashSet::new(), &anchor);
    assert_eq!(top_after, Some(px(325.0)));
}

#[test]
fn snapshot_recovers_anchor_from_rendered_slot() {
    let items: Vec<UiChatItem> = (0..12)
        .map(|idx| user(&format!("u{idx}"), "问题"))
        .collect();
    let heights = heights_for(&items, 100.0);
    let window = window_for(&items, &heights, Some(px(520.0)), false);
    let snapshot = super::snapshot_from_window(&window);
    let anchor = snapshot.anchor_at(px(540.0)).expect("应找到视口锚点");
    assert_eq!(anchor.block_id, "u5");
    assert_eq!(anchor.offset_y, px(40.0));
}

#[test]
fn estimates_cover_growth_for_expanded_work_group() {
    let items = vec![user("u1", "第一行\n第二行")];
    let block = DisplayBlock::Single(0);
    let collapsed = estimate_block_height(&block, &items, &HashSet::new());
    let mut expanded = HashSet::new();
    expanded.insert("work-group-w1".to_owned());
    let group = DisplayBlock::WorkGroup {
        id: "work-group-w1".to_owned(),
        start: 0,
        end: 3,
        in_progress: false,
    };
    let group_collapsed = estimate_block_height(&group, &items, &HashSet::new());
    let group_expanded = estimate_block_height(&group, &items, &expanded);
    assert!(collapsed > px(40.0));
    assert!(group_expanded > group_collapsed);
}

#[test]
fn snapshot_anchor_after_last_slot_uses_last_block() {
    let items: Vec<UiChatItem> = (0..3).map(|idx| user(&format!("u{idx}"), "问题")).collect();
    let heights = heights_for(&items, 100.0);
    let window = window_for(&items, &heights, Some(px(0.0)), false);
    let snapshot = super::snapshot_from_window(&window);
    let anchor = snapshot
        .anchor_at(px(999.0))
        .expect("超出末尾应回退到最后块");
    assert_eq!(anchor.block_id, "u2");
    assert_eq!(anchor.offset_y, px(100.0));
}

#[test]
fn missing_branch_anchor_returns_none_for_pixel_offset_fallback() {
    let items = vec![user("u1", "问题")];
    let heights = heights_for(&items, 100.0);
    let display = blocks(items.len());
    let anchor = ScrollAnchor {
        block_id: "old-branch-message".to_owned(),
        offset_y: px(12.0),
    };
    assert_eq!(
        viewport_top_for_anchor(&display, &items, &heights, &HashSet::new(), &anchor),
        None
    );
}
