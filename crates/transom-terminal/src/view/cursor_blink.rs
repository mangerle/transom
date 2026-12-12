//! 终端光标闪烁相位与空闲停闪。

use gpui_kit::*;

use super::TerminalView;
use crate::input::focus_bytes;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use std::time::{Duration, Instant};

const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// 终端光标空闲停闪时间；避免静止窗口因光标闪烁永久触发整窗重绘。
const CURSOR_BLINK_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

impl TerminalView {
    pub(super) fn handle_cursor_focus_change(&mut self, focused: bool, cx: &mut Context<Self>) {
        let mode = self.state.engine.lock().mode();
        if let Some(bytes) = focus_bytes(mode, focused) {
            self.write_input(&bytes);
        }
        self.cursor_blink_on = true;
        self.cursor_last_activity = Instant::now();
        cx.notify();
    }

    /// 闪烁只驱动光标相位，不触碰终端内容；失焦或关闭闪烁时定时器保持静默。
    pub(super) fn spawn_cursor_blink_task(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(CURSOR_BLINK_INTERVAL).await;
                let updated = this.update_in(cx, |view, window, cx| {
                    view.tick_cursor_blink(window, cx);
                });
                if updated.is_err() {
                    break;
                }
            }
        })
    }

    pub(super) fn tick_cursor_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blinking = self.focus_handle.is_focused(window) && self.profile.cursor_blink && {
            let engine = self.state.engine.lock();
            let style = engine.term().cursor_style();
            style.blinking
                && style.shape != CursorShape::Hidden
                && engine.mode().contains(TermMode::SHOW_CURSOR)
        };
        if blinking {
            if self.cursor_last_activity.elapsed() < CURSOR_BLINK_IDLE_TIMEOUT {
                self.cursor_blink_on = !self.cursor_blink_on;
                cx.notify();
            } else if !self.cursor_blink_on {
                self.cursor_blink_on = true;
                cx.notify();
            }
        } else if !self.cursor_blink_on {
            self.cursor_blink_on = true;
            cx.notify();
        }
    }
}
