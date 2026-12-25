//! 长会话消息流的实测行高虚拟化布局与滚动锚点计算。
//!
//! 设计原理（Why）：
//! - 消息块高度差异很大（单行状态、折叠工作组、长代码块），固定行高虚拟列表或固定
//!   末尾窗口都会造成滚动失真或大量无效布局；
//! - 渲染时通过 `on_prepaint` 记录每个稳定块 ID 的真实像素高度，未测量过的块用内容
//!   特征估算；虚拟窗口只构建视口附近少量块，并用上下占位撑起真实滚动范围；
//! - 阅读位置以稳定块 ID + 块内偏移作为锚点，历史加载或行高修正后仍能恢复到同一内容，
//!   而不是依赖容易漂移的绝对像素偏移。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::*;

use crate::app::ai::state::UiChatItem;
use crate::app::ai::work_group::{DisplayBlock, chat_item_id};

/// 块底部间距（与 `space::MD = 0.75rem` 在默认 16px 根字号下一致）。
const BLOCK_GAP_PX: f32 = 12.0;
/// 视口上下额外预渲染高度，保证快速滚动时相邻块已布局。
const OVERSCAN_PX: f32 = 420.0;
/// 首帧尚未获得真实滚动视口高度时使用的保守视口高度。
const FALLBACK_VIEWPORT_HEIGHT_PX: f32 = 640.0;
/// 估算正文单行字符数，仅用于未测量块的高度预估。
const ESTIMATED_LINE_CHARS: usize = 72;

/// 各对话共享的块实测高度缓存（实体渲染与 `on_prepaint` 回调共享）。
pub(super) type HeightCache = Rc<RefCell<HashMap<String, Pixels>>>;

/// 创建新的块实测高度缓存。
pub(super) fn new_height_cache() -> HeightCache {
    Rc::new(RefCell::new(HashMap::new()))
}

/// 展示块的阅读锚点：稳定块 ID 与块内相对视口顶部的偏移。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScrollAnchor {
    pub(super) block_id: String,
    pub(super) offset_y: Pixels,
}

impl ScrollAnchor {
    /// 从持久化字段构造锚点；非有限偏移按 0 处理。
    pub(super) fn from_state(block_id: Option<String>, offset_y: f32) -> Option<Self> {
        let block_id = block_id.filter(|id| !id.trim().is_empty())?;
        let offset = if offset_y.is_finite() {
            offset_y.max(0.0)
        } else {
            0.0
        };
        Some(Self {
            block_id,
            offset_y: px(offset),
        })
    }
}

/// 已渲染块的布局快照，用于把当前滚动位置换算回稳定锚点。
#[derive(Clone, Debug, Default)]
pub(super) struct LayoutSnapshot {
    slots: Vec<LayoutSlot>,
    viewport_height: Pixels,
}

impl LayoutSnapshot {
    fn from_window(window: &VirtualWindow) -> Self {
        Self {
            slots: window.slots.clone(),
            viewport_height: window.viewport_height,
        }
    }

    /// 返回本次布局采用的视口高度，供尚未拿到真实容器边界时估算底部偏移。
    pub(super) fn viewport_height(&self) -> Pixels {
        self.viewport_height
    }

    /// 根据视口顶部内容坐标找到所在块并换算块内偏移。
    pub(super) fn anchor_at(&self, viewport_top: Pixels) -> Option<ScrollAnchor> {
        let slot = self
            .slots
            .iter()
            .find(|slot| viewport_top >= slot.top && viewport_top < slot.top + slot.height)
            .or_else(|| {
                self.slots
                    .iter()
                    .rev()
                    .find(|slot| viewport_top >= slot.top + slot.height)
            })
            .or_else(|| self.slots.first())?;
        let raw = (f32::from(viewport_top) - f32::from(slot.top)).max(0.0);
        let clamped = raw.min(f32::from(slot.height).max(0.0));
        Some(ScrollAnchor {
            block_id: slot.key.clone(),
            offset_y: px(clamped),
        })
    }
}

/// 虚拟窗口内单个块的稳定键、内容顶部与高度。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LayoutSlot {
    pub(super) key: String,
    pub(super) top: Pixels,
    pub(super) height: Pixels,
}

/// 一次虚拟化布局计算的结果。
pub(super) struct VirtualWindow {
    /// 首个需要渲染的块下标。
    pub(super) start: usize,
    /// 结束块下标（不含）。
    pub(super) end: usize,
    /// 顶部占位高度。
    pub(super) top_spacer: Pixels,
    /// 底部占位高度。
    pub(super) bottom_spacer: Pixels,
    /// 本次布局采用的视口顶部内容坐标。
    pub(super) viewport_top: Pixels,
    /// 本次布局采用的视口高度。
    pub(super) viewport_height: Pixels,
    /// 当前视口顶部所在块下标（空列表为 `None`）。
    pub(super) top_visible_block: Option<usize>,
    /// 渲染范围内各块的布局槽位。
    pub(super) slots: Vec<LayoutSlot>,
}

/// 虚拟布局入参。
pub(super) struct VirtualLayoutParams<'a> {
    pub(super) blocks: &'a [DisplayBlock],
    pub(super) items: &'a [UiChatItem],
    pub(super) heights: &'a HashMap<String, Pixels>,
    pub(super) expanded_cards: &'a HashSet<String>,
    pub(super) viewport_height: Pixels,
    /// 非自动跟随场景下的期望视口顶部内容坐标。
    pub(super) requested_viewport_top: Option<Pixels>,
    /// 是否自动跟随底部。
    pub(super) auto_follow: bool,
}

/// 返回展示块的稳定键（零分配借用）。
pub(super) fn block_key<'a>(block: &'a DisplayBlock, items: &'a [UiChatItem]) -> &'a str {
    match block {
        DisplayBlock::Single(index) => items.get(*index).map(chat_item_id).unwrap_or(""),
        DisplayBlock::WorkGroup { id, .. } => id.as_str(),
    }
}

fn estimated_lines(text: &str) -> usize {
    let mut lines = 0usize;
    for line in text.lines() {
        if line.is_empty() {
            lines = lines.saturating_add(1);
        } else {
            lines =
                lines.saturating_add(line.chars().count().div_ceil(ESTIMATED_LINE_CHARS).max(1));
        }
    }
    lines.max(1)
}

/// 为尚未实测的块估算高度（包含块底部间距），仅用于撑起滚动范围。
pub(super) fn estimate_block_height(
    block: &DisplayBlock,
    items: &[UiChatItem],
    expanded_cards: &HashSet<String>,
) -> Pixels {
    let raw = match block {
        DisplayBlock::Single(index) => match items.get(*index) {
            Some(UiChatItem::UserText { text, images, .. }) => {
                52.0 + images.len() as f32 * 72.0 + estimated_lines(text) as f32 * 20.0
            }
            Some(UiChatItem::Reasoning { text, .. }) => 44.0 + estimated_lines(text) as f32 * 18.0,
            Some(UiChatItem::AssistantText { text, .. }) => {
                36.0 + estimated_lines(text) as f32 * 21.0
            }
            Some(UiChatItem::ToolCard { output, .. }) => {
                60.0 + output.lines().count().min(6) as f32 * 16.0
            }
            Some(UiChatItem::AuditNotice { .. }) => 42.0,
            None => 60.0,
        },
        DisplayBlock::WorkGroup { id, start, end, .. } => {
            if expanded_cards.contains(id) {
                72.0 + (*end).saturating_sub(*start) as f32 * 56.0
            } else {
                72.0
            }
        }
    };
    px(raw.clamp(40.0, 2000.0) + BLOCK_GAP_PX)
}

fn block_height(
    block: &DisplayBlock,
    items: &[UiChatItem],
    heights: &HashMap<String, Pixels>,
    expanded_cards: &HashSet<String>,
) -> Pixels {
    let key = block_key(block, items);
    heights
        .get(key)
        .copied()
        .unwrap_or_else(|| estimate_block_height(block, items, expanded_cards))
}

/// 计算把指定锚点块顶部对齐到视口顶部所需的滚动内容坐标。
pub(super) fn viewport_top_for_anchor(
    blocks: &[DisplayBlock],
    items: &[UiChatItem],
    heights: &HashMap<String, Pixels>,
    expanded_cards: &HashSet<String>,
    anchor: &ScrollAnchor,
) -> Option<Pixels> {
    let mut cursor = px(0.0);
    for block in blocks {
        let height = block_height(block, items, heights, expanded_cards);
        if block_key(block, items) == anchor.block_id {
            let offset = f32::from(anchor.offset_y)
                .max(0.0)
                .min(f32::from(height).max(0.0));
            return Some(px(f32::from(cursor) + offset));
        }
        cursor += height;
    }
    None
}

/// 计算表示消息流最底端的稳定锚点与对应的视口顶部偏移。
///
/// 将视口顶部定位到最后一块末尾后，虚拟布局会再按最大偏移裁剪，因此无论末尾块
/// 实际高度如何变化，恢复时都会稳定落在真正的底部；同步返回 `viewport_top`
/// 供锚点缺失回退时使用，避免与 GPUI 尚未生效的旧 `scroll_handle.offset()` 不一致。
pub(super) fn bottom_scroll_target(
    blocks: &[DisplayBlock],
    items: &[UiChatItem],
    heights: &HashMap<String, Pixels>,
    expanded_cards: &HashSet<String>,
    viewport_height: Pixels,
) -> Option<(ScrollAnchor, Pixels)> {
    let block = blocks.last()?;
    let mut total = 0.0f32;
    let mut last_height = px(0.0);
    for entry in blocks {
        let height = block_height(entry, items, heights, expanded_cards);
        total += f32::from(height);
        last_height = height;
    }
    let anchor = ScrollAnchor {
        block_id: block_key(block, items).to_owned(),
        offset_y: last_height,
    };
    let viewport_top = px((total - visible_height(viewport_height)).max(0.0));
    Some((anchor, viewport_top))
}

fn visible_height(viewport_height: Pixels) -> f32 {
    let raw = f32::from(viewport_height);
    if raw.is_finite() && raw > 0.0 {
        raw
    } else {
        FALLBACK_VIEWPORT_HEIGHT_PX
    }
}

/// 根据实测/估算高度计算本次需要渲染的块范围与上下占位。
pub(super) fn compute_virtual_window(params: VirtualLayoutParams<'_>) -> VirtualWindow {
    let VirtualLayoutParams {
        blocks,
        items,
        heights,
        expanded_cards,
        viewport_height,
        requested_viewport_top,
        auto_follow,
    } = params;
    let viewport_height = visible_height(viewport_height);
    let mut measured = Vec::with_capacity(blocks.len());
    let mut total = 0.0f32;
    for block in blocks {
        let height = block_height(block, items, heights, expanded_cards);
        measured.push((block_key(block, items).to_owned(), height, total));
        total += f32::from(height);
    }
    let max_top = (total - viewport_height).max(0.0);
    let viewport_top = if auto_follow {
        max_top
    } else {
        requested_viewport_top
            .map(f32::from)
            .unwrap_or(0.0)
            .clamp(0.0, max_top)
    };
    let visible_start = (viewport_top - OVERSCAN_PX).max(0.0);
    let visible_end = viewport_top + viewport_height + OVERSCAN_PX;

    let mut start = None;
    let mut end = 0usize;
    let mut top_spacer = 0.0f32;
    let mut top_visible = None;
    for (idx, (_, height, top)) in measured.iter().enumerate() {
        let bottom = *top + f32::from(*height);
        if top_visible.is_none() && viewport_top >= *top && viewport_top < bottom {
            top_visible = Some(idx);
        }
        if bottom > visible_start && *top < visible_end {
            if start.is_none() {
                start = Some(idx);
                top_spacer = *top;
            }
            end = idx + 1;
        }
    }
    if start.is_none() && !measured.is_empty() {
        let fallback = measured
            .iter()
            .rposition(|(_, _, top)| viewport_top >= *top)
            .unwrap_or(0);
        start = Some(fallback);
        top_spacer = measured[fallback].2;
        end = fallback + 1;
    }
    if top_visible.is_none() && !measured.is_empty() {
        top_visible = Some(measured.len().saturating_sub(1));
    }
    let start = start.unwrap_or(0);
    let mut slots = Vec::with_capacity(end.saturating_sub(start));
    let mut end_bottom = top_spacer;
    if start < end {
        end_bottom = measured[end - 1].2 + f32::from(measured[end - 1].1);
        for (key, height, top) in &measured[start..end] {
            slots.push(LayoutSlot {
                key: key.clone(),
                top: px(*top),
                height: *height,
            });
        }
    }
    let bottom_spacer = (total - end_bottom).max(0.0);
    VirtualWindow {
        start,
        end,
        top_spacer: px(top_spacer),
        bottom_spacer: px(bottom_spacer),
        viewport_top: px(viewport_top),
        viewport_height: px(viewport_height),
        top_visible_block: top_visible,
        slots,
    }
}

/// 记录 `on_prepaint` 测得的真实块高度；高度稳定后不重复刷新窗口。
/// 返回本次是否更新了高度缓存。
pub(super) fn record_measured_height(
    cache: &HeightCache,
    key: &str,
    height: Pixels,
    request_refresh: bool,
    window: &mut Window,
) -> bool {
    let next = f32::from(height);
    if !next.is_finite() || next <= 0.5 || key.is_empty() {
        return false;
    }
    let changed = {
        let mut map = cache.borrow_mut();
        match map.get(key) {
            Some(previous) if (f32::from(*previous) - next).abs() <= 0.5 => false,
            _ => {
                map.insert(key.to_owned(), height);
                true
            }
        }
    };
    if changed && request_refresh {
        window.refresh();
    }
    changed
}

/// 从虚拟窗口生成布局快照供滚动锚点换算。
pub(super) fn snapshot_from_window(window: &VirtualWindow) -> LayoutSnapshot {
    LayoutSnapshot::from_window(window)
}

#[cfg(test)]
#[path = "virtual_scroll_tests.rs"]
mod tests;
