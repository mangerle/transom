//! AI 审批裁决响应与审计锚点写入动作。

use gpui_kit::*;
use transom_core::AiCommand;

use super::state_types::UiChatItem;
use super::view::AiAssistantView;

impl AiAssistantView {
    pub(in crate::app::ai) fn respond_approval(
        &mut self,
        request_id: &str,
        decision: transom_core::AiApprovalDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matched = self
            .state
            .run
            .pending_approvals
            .iter()
            .find(|a| a.request_id == request_id)
            .cloned();
        let handoff_cmd = matched
            .as_ref()
            .map(|a| a.detail.clone())
            .unwrap_or_default();
        let run_generation = matched.as_ref().map(|a| a.run_generation).unwrap_or(0);
        if !self.send_ai_command(
            AiCommand::RespondApproval {
                request_id: request_id.to_owned(),
                run_generation,
                decision: decision.clone(),
            },
            cx,
        ) {
            return;
        }
        if let Some(approval) = matched {
            let (approved, label) = match &decision {
                transom_core::AiApprovalDecision::AllowOnce => (
                    true,
                    rust_i18n::t!("ai.approval_allowed_once", title = approval.title.as_str())
                        .to_string(),
                ),
                transom_core::AiApprovalDecision::AllowPrefix { prefix } => (
                    true,
                    rust_i18n::t!("ai.approval_allowed_prefix", prefix = prefix.as_str())
                        .to_string(),
                ),
                transom_core::AiApprovalDecision::HandoffToTerminal => (
                    true,
                    rust_i18n::t!(
                        "ai.approval_handoff_manual",
                        title = approval.title.as_str()
                    )
                    .to_string(),
                ),
                transom_core::AiApprovalDecision::RejectWithFeedback { reason } => {
                    let r = reason.trim();
                    if r.is_empty() {
                        (
                            false,
                            rust_i18n::t!("ai.approval_rejected", title = approval.title.as_str())
                                .to_string(),
                        )
                    } else {
                        (
                            false,
                            rust_i18n::t!(
                                "ai.approval_rejected_reason",
                                title = approval.title.as_str(),
                                reason = r
                            )
                            .to_string(),
                        )
                    }
                }
            };
            self.message_stream.update(cx, |stream, cx| {
                let idx = stream.item_count();
                stream.push_item(
                    UiChatItem::AuditNotice {
                        id: format!("audit-{idx}"),
                        approved,
                        label,
                        host_label: approval.host_label,
                    },
                    cx,
                );
            });
        }
        self.state
            .run
            .pending_approvals
            .retain(|a| a.request_id != request_id);
        self.approval_feedback_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        if matches!(
            decision,
            transom_core::AiApprovalDecision::HandoffToTerminal
        ) {
            self.handle_handoff_focus_request(handoff_cmd, cx);
        }
        cx.notify();
    }
}
