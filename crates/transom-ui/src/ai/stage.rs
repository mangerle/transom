//! AI 运行阶段的本地化渲染与慢响应分类。

use transom_core::AiRunStage;

/// 将强类型运行阶段渲染为当前语言的展示文案。
pub(in crate::app::ai) fn stage_label(stage: &AiRunStage) -> String {
    match stage {
        AiRunStage::PreparingContext => rust_i18n::t!("ai.stage_preparing_context").to_string(),
        AiRunStage::StartingAcpAgent => rust_i18n::t!("ai.stage_starting_acp").to_string(),
        AiRunStage::RestoringAcpSession => rust_i18n::t!("ai.stage_restoring_acp").to_string(),
        AiRunStage::WaitingModel => rust_i18n::t!("ai.stage_waiting_model").to_string(),
        AiRunStage::Thinking => rust_i18n::t!("ai.stage_thinking").to_string(),
        AiRunStage::GeneratingReply => rust_i18n::t!("ai.stage_generating").to_string(),
        AiRunStage::ExecutingTool { summary } => {
            rust_i18n::t!("ai.stage_executing_tool", summary = summary.as_str()).to_string()
        }
        AiRunStage::AwaitingApproval { summary } => {
            rust_i18n::t!("ai.stage_awaiting_approval", summary = summary.as_str()).to_string()
        }
        AiRunStage::Stopping => rust_i18n::t!("ai.stage_stopping").to_string(),
        AiRunStage::Notice { text } => text.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::stage_label;
    use transom_core::AiRunStage;

    #[test]
    fn notice_and_dynamic_stage_payloads_are_preserved() {
        let notice = AiRunStage::Notice {
            text: "自定义阶段说明".to_owned(),
        };
        assert_eq!(stage_label(&notice), "自定义阶段说明");
        let tool = AiRunStage::ExecutingTool {
            summary: "df -h".to_owned(),
        };
        assert!(stage_label(&tool).contains("df -h"));
        let approval = AiRunStage::AwaitingApproval {
            summary: "写入配置".to_owned(),
        };
        assert!(stage_label(&approval).contains("写入配置"));
    }
}
