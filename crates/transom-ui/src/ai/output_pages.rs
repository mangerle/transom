//! 长代码块与超大工具输出的分页窗口模型及共享分页状态。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

/// 长代码块每页最多渲染的行数。
pub(in crate::app::ai) const CODE_BLOCK_PAGE_LINES: usize = 120;
/// 工具展开输出每页最多渲染的行数。
pub(in crate::app::ai) const TOOL_OUTPUT_PAGE_LINES: usize = 120;
/// 运行中工具卡片折叠预览最多保留的尾部行数。
pub(in crate::app::ai) const LIVE_OUTPUT_TAIL_LINES: usize = 80;

/// 分页切换回调：参数为分页键与目标页下标（从 0 开始）。
pub(in crate::app::ai) type OutputPageCallback = Rc<dyn Fn(String, usize, &mut Window, &mut App)>;

/// 计算后的可见页窗口（行区间为 `[start_line, end_line)`，页下标从 0 开始）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app::ai) struct PageWindow {
    pub(in crate::app::ai) page: usize,
    pub(in crate::app::ai) page_count: usize,
    pub(in crate::app::ai) start_line: usize,
    pub(in crate::app::ai) end_line: usize,
    pub(in crate::app::ai) total_lines: usize,
}

impl PageWindow {
    /// 根据总行数、每页行数与请求页计算夹紧后的分页窗口。
    pub(in crate::app::ai) fn compute(
        total_lines: usize,
        page_size: usize,
        requested_page: usize,
    ) -> Self {
        let page_size = page_size.max(1);
        let page_count = total_lines.div_ceil(page_size).max(1);
        let page = requested_page.min(page_count.saturating_sub(1));
        let start_line = page.saturating_mul(page_size).min(total_lines);
        let end_line = start_line.saturating_add(page_size).min(total_lines);
        Self {
            page,
            page_count,
            start_line,
            end_line,
            total_lines,
        }
    }

    /// 是否存在上一页。
    pub(in crate::app::ai) fn has_prev(&self) -> bool {
        self.page > 0
    }

    /// 是否存在下一页。
    pub(in crate::app::ai) fn has_next(&self) -> bool {
        self.page.saturating_add(1) < self.page_count
    }
}

/// 消息流级共享分页状态：按键记录用户显式选择的页下标。
#[derive(Clone, Default)]
pub(in crate::app::ai) struct OutputPages {
    pages: Rc<RefCell<HashMap<String, usize>>>,
}

impl OutputPages {
    /// 计算指定键的分页窗口；尚未显式翻页时可按需默认停在尾页。
    pub(in crate::app::ai) fn window(
        &self,
        key: &str,
        total_lines: usize,
        page_size: usize,
        prefer_tail: bool,
    ) -> PageWindow {
        let requested = self
            .pages
            .borrow()
            .get(key)
            .copied()
            .unwrap_or(if prefer_tail { usize::MAX } else { 0 });
        PageWindow::compute(total_lines, page_size, requested)
    }

    /// 记录用户显式选择的页下标。
    pub(in crate::app::ai) fn set_page(&self, key: &str, page: usize) {
        self.pages.borrow_mut().insert(key.to_owned(), page);
    }

    /// 清空全部对话分页状态（切换/清空会话时调用）。
    pub(in crate::app::ai) fn clear(&self) {
        self.pages.borrow_mut().clear();
    }
}

/// 截取输出末尾最多 `max_lines` 行用于运行中折叠预览，避免每帧克隆超大输出。
pub(in crate::app::ai) fn bounded_output_tail(output: &str, max_lines: usize) -> String {
    let max_lines = max_lines.max(1);
    let tail: Vec<&str> = output.lines().rev().take(max_lines).collect();
    if tail.len() < max_lines {
        return output.to_owned();
    }
    tail.into_iter().rev().collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::{OutputPages, PageWindow, bounded_output_tail};

    #[test]
    fn page_window_clamps_and_reports_navigation() {
        let first = PageWindow::compute(250, 120, 0);
        assert_eq!(
            (first.start_line, first.end_line, first.page_count),
            (0, 120, 3)
        );
        assert!(!first.has_prev());
        assert!(first.has_next());
        let last = PageWindow::compute(250, 120, usize::MAX);
        assert_eq!((last.page, last.start_line, last.end_line), (2, 240, 250));
        assert!(last.has_prev());
        assert!(!last.has_next());
        let empty = PageWindow::compute(0, 120, 9);
        assert_eq!((empty.page, empty.page_count, empty.end_line), (0, 1, 0));
    }

    #[test]
    fn pages_share_explicit_selection_and_prefer_tail_default() {
        let pages = OutputPages::default();
        assert_eq!(pages.window("code-1", 500, 120, true).page, 4);
        assert_eq!(pages.window("code-1", 500, 120, false).page, 0);
        pages.set_page("code-1", 1);
        assert_eq!(pages.window("code-1", 500, 120, true).page, 1);
        pages.clear();
        assert_eq!(pages.window("code-1", 500, 120, true).page, 4);
    }

    #[test]
    fn bounded_tail_keeps_only_recent_lines() {
        let text = (1..=200)
            .map(|n| format!("line-{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tail = bounded_output_tail(&text, 80);
        assert!(tail.starts_with("line-121"));
        assert!(tail.ends_with("line-200"));
        assert_eq!(tail.lines().count(), 80);
        assert_eq!(bounded_output_tail("a\nb", 80), "a\nb");
    }
}
