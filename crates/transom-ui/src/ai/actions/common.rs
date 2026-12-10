//! AI 面板通用命令发送与错误展示。

use gpui_kit::*;
use transom_core::{AiCommand, AppCommand};

use super::super::view::AiAssistantView;

impl AiAssistantView {
    /// 在 AI 面板展示控制平面通信错误。
    pub(crate) fn report_command_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.state.view.status_error = Some(error);
        cx.notify();
    }

    /// 向控制平面提交 AI 命令；通道满或关闭时在当前面板展示错误并返回失败。
    pub(in crate::app::ai) fn send_ai_command(
        &mut self,
        command: AiCommand,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.command_tx.try_send(AppCommand::Ai(Box::new(command))) {
            Ok(()) => true,
            Err(err) => {
                self.state.view.status_error = Some(
                    rust_i18n::t!("ai.command_send_failed", error = err.to_string()).to_string(),
                );
                cx.notify();
                false
            }
        }
    }
}
