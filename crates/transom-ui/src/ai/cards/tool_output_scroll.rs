//! 工具输出滚动状态：运行中自动跟随尾部，用户向上滚动后锁定当前位置。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::*;

/// 判定距离底部多远以内重新恢复自动跟随。
const FOLLOW_BOTTOM_THRESHOLD_PX: f32 = 24.0;
/// 滚轮增量防抖阈值。
const SCROLL_DELTA_EPSILON_PX: f32 = 0.5;

/// 单个工具卡片的输出滚动会话。
#[derive(Clone)]
pub(in crate::app::ai) struct ToolOutputState {
    scroll_handle: ScrollHandle,
    follow_tail: Rc<Cell<bool>>,
}

impl ToolOutputState {
    fn new() -> Self {
        Self {
            scroll_handle: ScrollHandle::new(),
            follow_tail: Rc::new(Cell::new(true)),
        }
    }

    /// 返回供滚动容器绑定与读取偏移的句柄副本。
    pub(in crate::app::ai) fn scroll_handle(&self) -> ScrollHandle {
        self.scroll_handle.clone()
    }

    /// 运行中且处于跟随态时，在每次渲染前请求滚动到底部。
    pub(in crate::app::ai) fn prepare_auto_follow(&self, running: bool) {
        if running && self.follows_tail() {
            self.scroll_handle.scroll_to_bottom();
        }
    }

    /// 处理用户在该输出容器内的滚动，向上阅读时锁定、回到底部时恢复跟随。
    pub(in crate::app::ai) fn on_scroll(&self, event: &ScrollEvent) {
        let dy = f32::from(event.delta.pixel_delta(px(16.0)).y);
        let max_y = f32::from(self.scroll_handle.max_offset().y);
        let offset_y = -f32::from(self.scroll_handle.offset().y);
        let distance_to_bottom = (max_y - offset_y).max(0.0);
        let next = next_follow_tail(self.follow_tail.get(), dy, distance_to_bottom);
        self.follow_tail.set(next);
    }

    /// 当前是否允许自动跟随输出尾部。
    pub(in crate::app::ai) fn follows_tail(&self) -> bool {
        self.follow_tail.get()
    }
}

fn next_follow_tail(following: bool, dy: f32, distance_to_bottom: f32) -> bool {
    if dy > SCROLL_DELTA_EPSILON_PX {
        false
    } else if dy < -SCROLL_DELTA_EPSILON_PX {
        following || distance_to_bottom <= FOLLOW_BOTTOM_THRESHOLD_PX
    } else {
        following
    }
}

/// 消息流级工具输出滚动会话注册表，按工具卡片稳定 ID 复用滚动位置与锁定状态。
#[derive(Clone, Default)]
pub(in crate::app::ai) struct ToolOutputSessions {
    sessions: Rc<RefCell<HashMap<String, ToolOutputState>>>,
}

impl ToolOutputSessions {
    /// 获取或创建指定工具卡片的输出滚动会话。
    pub(in crate::app::ai) fn session(&self, id: &str) -> ToolOutputState {
        let mut map = self.sessions.borrow_mut();
        if let Some(existing) = map.get(id) {
            return existing.clone();
        }
        let state = ToolOutputState::new();
        map.insert(id.to_owned(), state.clone());
        state
    }

    /// 清空全部会话（切换/清空会话时释放旧句柄）。
    pub(in crate::app::ai) fn clear(&self) {
        self.sessions.borrow_mut().clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.sessions.borrow().len()
    }
}

#[cfg(test)]
mod tests {
    use super::{ToolOutputSessions, next_follow_tail};

    #[test]
    fn follow_tail_locks_on_scroll_up_and_resumes_near_bottom() {
        assert!(!next_follow_tail(true, 4.0, 200.0));
        assert!(!next_follow_tail(false, 0.0, 0.0));
        assert!(next_follow_tail(false, -4.0, 10.0));
        assert!(!next_follow_tail(false, -4.0, 80.0));
        assert!(next_follow_tail(true, -4.0, 80.0));
    }

    #[test]
    fn sessions_reuse_state_per_tool_id_until_cleared() {
        let sessions = ToolOutputSessions::default();
        let first = sessions.session("tool-1");
        first.follow_tail.set(false);
        assert!(!sessions.session("tool-1").follows_tail());
        assert!(sessions.session("tool-2").follows_tail());
        assert_eq!(sessions.len(), 2);
        sessions.clear();
        assert_eq!(sessions.len(), 0);
        assert!(sessions.session("tool-1").follows_tail());
    }
}
