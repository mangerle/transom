//! 对话消息流左侧轮次导航的数据模型：提取用户提问、助手回复摘要、时间戳与长对话聚合槽位。

use chrono::{DateTime, Datelike, Local, Utc, Weekday};

use super::state::UiChatItem;
use super::work_group::DisplayBlock;

/// 超过该轮数时，将较早的历史轮次聚合成顶部竖胶囊以保持轨道紧凑。
pub(super) const MAX_UNGROUPED_TURNS: usize = 8;
/// 长对话折叠时保留在末尾以单圆点呈现的最近轮数。
const TAIL_SINGLE_DOTS: usize = 7;

/// 导航条中的单条用户轮次锚点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnNavEntry {
    pub(super) block_idx: usize,
    pub(super) turn_no: usize,
    pub(super) preview: String,
    pub(super) reply_preview: String,
    pub(super) timestamp: Option<DateTime<Utc>>,
}

/// 导航轨道上的单个渲染槽位：单轮圆点或多轮聚合竖胶囊。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TurnNavSlot {
    Single(usize),
    Group { start: usize, end: usize },
}

impl TurnNavSlot {
    /// 判断该槽位是否覆盖指定轮次索引。
    pub(super) fn contains(self, entry_idx: usize) -> bool {
        match self {
            Self::Single(idx) => idx == entry_idx,
            Self::Group { start, end } => (start..end).contains(&entry_idx),
        }
    }

    /// 点击槽位时默认跳转的目标轮次索引（单轮为自身，聚合组为组内首轮）。
    pub(super) fn primary_entry_idx(self) -> usize {
        match self {
            Self::Single(idx) => idx,
            Self::Group { start, .. } => start,
        }
    }
}

fn compact_preview(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn find_turn_reply_preview(blocks: &[DisplayBlock], items: &[UiChatItem], start: usize) -> String {
    let mut latest_reply: Option<&str> = None;
    for block in blocks.iter().skip(start.saturating_add(1)) {
        if let DisplayBlock::Single(item_index) = block
            && let Some(item) = items.get(*item_index)
        {
            match item {
                UiChatItem::UserText { .. } => break,
                UiChatItem::AssistantText { text, .. } if !text.trim().is_empty() => {
                    latest_reply = Some(text.as_str());
                }
                _ => {}
            }
        }
    }
    latest_reply
        .map(|text| compact_preview(text, 110))
        .unwrap_or_default()
}

/// 从已分组的展示块中提取所有用户提问锚点及对应助手回复摘要。
pub(super) fn collect_turn_nav_entries(
    items: &[UiChatItem],
    blocks: &[DisplayBlock],
) -> Vec<TurnNavEntry> {
    let mut entries: Vec<TurnNavEntry> = Vec::new();
    for (block_idx, block) in blocks.iter().enumerate() {
        if let DisplayBlock::Single(item_index) = block
            && let Some(UiChatItem::UserText {
                text, timestamp, ..
            }) = items.get(*item_index)
        {
            let turn_no = entries.len() + 1;
            entries.push(TurnNavEntry {
                block_idx,
                turn_no,
                preview: compact_preview(text, 60),
                reply_preview: find_turn_reply_preview(blocks, items, block_idx),
                timestamp: *timestamp,
            });
        }
    }
    entries
}

/// 将轮次列表映射为导航槽位：短对话每轮一个圆点；长对话将前部旧轮次聚合成 1~2 个竖胶囊。
pub(super) fn build_turn_nav_slots(total: usize) -> Vec<TurnNavSlot> {
    if total == 0 {
        return Vec::new();
    }
    if total <= MAX_UNGROUPED_TURNS {
        return (0..total).map(TurnNavSlot::Single).collect();
    }
    let overflow = total.saturating_sub(TAIL_SINGLE_DOTS);
    let mut slots = Vec::with_capacity(TAIL_SINGLE_DOTS + 2);
    if overflow <= 4 {
        slots.push(TurnNavSlot::Group {
            start: 0,
            end: overflow,
        });
    } else {
        let mid = overflow / 2;
        slots.push(TurnNavSlot::Group { start: 0, end: mid });
        slots.push(TurnNavSlot::Group {
            start: mid,
            end: overflow,
        });
    }
    for idx in overflow..total {
        slots.push(TurnNavSlot::Single(idx));
    }
    slots
}

/// 根据当前视口顶部元素索引与是否位于底部，计算应当高亮的轮次索引。
pub(super) fn resolve_active_nav_dot(
    entries: &[TurnNavEntry],
    top_item: usize,
    at_bottom: bool,
) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    if at_bottom {
        return Some(entries.len() - 1);
    }
    let idx = entries
        .iter()
        .rposition(|e| e.block_idx <= top_item)
        .unwrap_or(0);
    Some(idx)
}

/// 将单轮时间戳格式化为本地 `HH:MM`。
pub(super) fn format_turn_time(ts: Option<DateTime<Utc>>) -> String {
    ts.map(|time| time.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn localized_weekday(weekday: Weekday) -> String {
    match weekday {
        Weekday::Mon => rust_i18n::t!("ai.weekday_mon").to_string(),
        Weekday::Tue => rust_i18n::t!("ai.weekday_tue").to_string(),
        Weekday::Wed => rust_i18n::t!("ai.weekday_wed").to_string(),
        Weekday::Thu => rust_i18n::t!("ai.weekday_thu").to_string(),
        Weekday::Fri => rust_i18n::t!("ai.weekday_fri").to_string(),
        Weekday::Sat => rust_i18n::t!("ai.weekday_sat").to_string(),
        Weekday::Sun => rust_i18n::t!("ai.weekday_sun").to_string(),
    }
}

/// 生成聚合组浮层的副标题（组内日期时间范围 + 轮数）。
pub(super) fn format_group_subtitle(entries: &[TurnNavEntry]) -> String {
    let turns_text = rust_i18n::t!("ai.turns_count", count = entries.len()).to_string();
    let first = entries.iter().find_map(|e| e.timestamp);
    let last = entries.iter().rev().find_map(|e| e.timestamp);
    let (Some(first), Some(last)) = (first, last) else {
        return turns_text;
    };
    let start = first.with_timezone(&Local);
    let end = last.with_timezone(&Local);
    let day = rust_i18n::t!(
        "ai.overview_day",
        month = start.month(),
        day = start.day(),
        weekday = localized_weekday(start.weekday())
    )
    .to_string();
    let range = if start.date_naive() == end.date_naive() {
        format!("{} - {}", start.format("%H:%M"), end.format("%H:%M"))
    } else {
        format!(
            "{} - {}/{} {}",
            start.format("%H:%M"),
            end.month(),
            end.day(),
            end.format("%H:%M")
        )
    };
    format!("{day}, {range} · {turns_text}")
}

#[cfg(test)]
mod tests {
    use super::{
        TurnNavEntry, TurnNavSlot, build_turn_nav_slots, collect_turn_nav_entries,
        format_group_subtitle, format_turn_time, resolve_active_nav_dot,
    };
    use crate::ai::state::{UiChatItem, UserMessageDelivery};
    use crate::ai::work_group::DisplayBlock;
    use chrono::TimeZone;

    fn user_item(id: &str, text: &str, ts: Option<chrono::DateTime<chrono::Utc>>) -> UiChatItem {
        UiChatItem::UserText {
            id: id.to_owned(),
            text: text.to_owned(),
            images: Vec::new(),
            timestamp: ts,
            delivery: UserMessageDelivery::None,
        }
    }

    #[test]
    fn collects_user_turns_with_reply_preview() {
        let t1 = chrono::Utc
            .with_ymd_and_hms(2026, 12, 30, 8, 47, 0)
            .unwrap();
        let t2 = chrono::Utc
            .with_ymd_and_hms(2026, 12, 30, 9, 41, 0)
            .unwrap();
        let u1 = user_item("u1", "检查磁盘\n并分析大文件", Some(t1));
        let r1 = UiChatItem::Reasoning {
            id: "r1".to_owned(),
            text: "思考中".to_owned(),
            streaming: false,
        };
        let a1 = UiChatItem::AssistantText {
            id: "a1".to_owned(),
            text: "已完成磁盘分析。\n根分区使用 42%。".to_owned(),
            model: None,
            tokens_per_sec: None,
            streaming: false,
            cached_segments: None,
        };
        let long_text =
            "请帮我排查线上服务器内存泄漏和数据库连接池耗尽的根本原因并给出完整方案，谢谢！"
                .repeat(2);
        let u2 = user_item("u2", &long_text, Some(t2));
        let items = vec![u1, r1, a1, u2];
        let blocks = vec![
            DisplayBlock::Single(0),
            DisplayBlock::WorkGroup {
                id: "wg1".to_owned(),
                start: 1,
                end: 2,
                in_progress: false,
            },
            DisplayBlock::Single(2),
            DisplayBlock::Single(3),
        ];
        let nav = collect_turn_nav_entries(&items, &blocks);
        assert_eq!(nav.len(), 2);
        assert_eq!(nav[0].block_idx, 0);
        assert_eq!(nav[0].turn_no, 1);
        assert_eq!(nav[0].preview, "检查磁盘 并分析大文件");
        assert_eq!(nav[0].reply_preview, "已完成磁盘分析。 根分区使用 42%。");
        assert_eq!(nav[1].block_idx, 3);
        assert_eq!(nav[1].turn_no, 2);
        assert_eq!(nav[1].reply_preview, "");
        assert!(nav[1].preview.ends_with('…'));
        assert!(!format_turn_time(nav[0].timestamp).is_empty());
        assert!(format_group_subtitle(&nav).contains('·'));
    }

    #[test]
    fn groups_only_when_conversation_exceeds_compact_limit() {
        let short = build_turn_nav_slots(5);
        assert_eq!(short.len(), 5);
        assert!(short.iter().all(|s| matches!(s, TurnNavSlot::Single(_))));

        let medium = build_turn_nav_slots(10);
        assert_eq!(medium[0], TurnNavSlot::Group { start: 0, end: 3 });
        assert_eq!(medium.len(), 8);
        assert_eq!(medium[7], TurnNavSlot::Single(9));

        let long = build_turn_nav_slots(18);
        assert_eq!(long[0], TurnNavSlot::Group { start: 0, end: 5 });
        assert_eq!(long[1], TurnNavSlot::Group { start: 5, end: 11 });
        assert_eq!(long.len(), 9);
        assert_eq!(long[8], TurnNavSlot::Single(17));
    }

    #[test]
    fn resolves_active_dot_from_scroll_position() {
        let entries = vec![
            TurnNavEntry {
                block_idx: 0,
                turn_no: 1,
                preview: "q1".to_owned(),
                reply_preview: String::new(),
                timestamp: None,
            },
            TurnNavEntry {
                block_idx: 3,
                turn_no: 2,
                preview: "q2".to_owned(),
                reply_preview: String::new(),
                timestamp: None,
            },
            TurnNavEntry {
                block_idx: 7,
                turn_no: 3,
                preview: "q3".to_owned(),
                reply_preview: String::new(),
                timestamp: None,
            },
        ];
        assert_eq!(resolve_active_nav_dot(&[], 0, false), None);
        assert_eq!(resolve_active_nav_dot(&entries, 0, false), Some(0));
        assert_eq!(resolve_active_nav_dot(&entries, 2, false), Some(0));
        assert_eq!(resolve_active_nav_dot(&entries, 3, false), Some(1));
        assert_eq!(resolve_active_nav_dot(&entries, 6, false), Some(1));
        assert_eq!(resolve_active_nav_dot(&entries, 7, false), Some(2));
        // 即使 top_item 仍在前一个块，只要滚动条已触底就应高亮最后一轮
        assert_eq!(resolve_active_nav_dot(&entries, 3, true), Some(2));
    }
}
