//! AI 面板会话长期目标交互动作：打开编辑抽屉、保存、关联项与卡片控制命令。

use gpui_kit::*;
use transom_core::{AiCommand, AiGoalLinkKind};

use super::cards::goal_card::GoalCardAction;
use super::state::AiDrawerTab;
use super::view::AiAssistantView;

impl AiAssistantView {
    /// 打开目标抽屉并从当前会话目标同步表单内容。
    pub(in crate::app::ai) fn open_goal_drawer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let goal = self.state.active_goal().cloned();
        self.goal_form.sync_from(goal.as_ref(), window, cx);
        self.state.view.active_popup = super::state::AiActivePopup::None;
        self.state.view.drawer = AiDrawerTab::Goal;
        cx.notify();
    }

    /// 读取目标抽屉表单并创建或更新当前会话目标。
    pub(in crate::app::ai) fn save_goal_from_drawer(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.goal_no_conversation").to_string());
            cx.notify();
            return;
        };
        let draft = match self.goal_form.read_draft(cx) {
            Ok(draft) => draft,
            Err(error) => {
                self.state.view.status_error = Some(error);
                cx.notify();
                return;
            }
        };
        let existing_active = self
            .state
            .goal_for_conversation(&conversation_id)
            .is_some_and(|goal| !goal.status.is_terminal());
        let command = if existing_active {
            AiCommand::UpdateGoal {
                conversation_id,
                draft,
            }
        } else {
            AiCommand::CreateGoal {
                conversation_id,
                draft,
            }
        };
        if self.send_ai_command(command, cx) {
            self.state.view.drawer = AiDrawerTab::Chat;
        }
        cx.notify();
    }

    /// 处理目标卡片或抽屉触发的目标控制动作。
    pub(in crate::app::ai) fn handle_goal_action(
        &mut self,
        action: GoalCardAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.goal_no_conversation").to_string());
            cx.notify();
            return;
        };
        let command = match action {
            GoalCardAction::Edit => {
                self.open_goal_drawer(window, cx);
                return;
            }
            GoalCardAction::Pause => AiCommand::PauseGoal { conversation_id },
            GoalCardAction::Resume => AiCommand::ResumeGoal { conversation_id },
            GoalCardAction::Complete => AiCommand::CompleteGoal { conversation_id },
            GoalCardAction::Stop => AiCommand::StopGoal { conversation_id },
            GoalCardAction::Clear => AiCommand::ClearGoal { conversation_id },
            GoalCardAction::Unlink(id) => AiCommand::UnlinkGoalItem {
                conversation_id,
                id,
            },
        };
        self.send_ai_command(command, cx);
        cx.notify();
    }

    /// 将抽屉输入框中的运维目标或任务单关联到当前会话目标。
    pub(in crate::app::ai) fn link_goal_item(
        &mut self,
        kind: AiGoalLinkKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conversation_id) = self.state.conversation.active_conversation_id.clone() else {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.goal_no_conversation").to_string());
            cx.notify();
            return;
        };
        let (id, title) = self.goal_form.read_link(cx);
        if id.is_empty() {
            self.state.view.status_error =
                Some(rust_i18n::t!("ai.goal_link_id_required").to_string());
            cx.notify();
            return;
        }
        if self.send_ai_command(
            AiCommand::LinkGoalItem {
                conversation_id,
                kind,
                id,
                title,
            },
            cx,
        ) {
            self.goal_form.link_id_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
            self.goal_form.link_title_input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
        cx.notify();
    }
}
