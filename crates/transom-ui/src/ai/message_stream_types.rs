//! 消息流实体对外契约：向上冒泡的交互事件与向下注入的运行态快照。

use std::time::Instant;

use super::task_bar::UiManagedTask;
use transom_core::{AiRunStage, AiRunState};

/// 消息流实体向父视图发出的交互意图事件。
#[derive(Debug, Clone)]
pub(in crate::app::ai) enum MessageStreamEvent {
    ToggleCard(String),
    RollbackCheckpoint(String),
    SendQuickPrompt(String),
    CopyText {
        key: String,
        text: String,
    },
    SendToTerminal(String),
    SaveSnippet {
        name: String,
        command: String,
    },
    RevertRemoteFile {
        host: String,
        target: String,
        backup: String,
    },
    JumpToTerminal(String),
    SubagentAction {
        action: String,
        task_id: String,
    },
    /// 阅读位置或卡片展开状态发生变化，需要防抖持久化。
    ViewStateChanged,
    ContinueAfterPause,
    /// 请求停止当前可见运行（由等待占位行上的停止按钮触发）。
    StopCurrentRun,
    /// 从指定助手回复重新生成新一轮回答。
    RegenerateMessage(String),
    /// 从指定消息条目分叉出新对话。
    ForkConversation(String),
    PreviewImage {
        title: String,
        base64: String,
    },
}

/// 消息流底部独立展示的运行终态横幅。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app::ai) enum AiStatusBanner {
    /// 普通运行或配置错误：危险色与错误图标。
    Error(String),
    /// 用户取消：中性色与停止图标，不提供继续按钮。
    Cancelled(String),
    /// 轮次上限暂停：警告色与警告图标，提供继续按钮。
    Paused(String),
}

impl AiStatusBanner {
    /// 由界面状态字段解析终态横幅；暂停优先于取消，取消优先于普通错误。
    pub(in crate::app::ai) fn resolve(
        error: Option<&str>,
        paused: bool,
        cancelled: bool,
    ) -> Option<Self> {
        let detail = error.map(str::trim).filter(|text| !text.is_empty());
        if paused {
            return Some(Self::Paused(detail.map(str::to_owned).unwrap_or_else(
                || rust_i18n::t!("ai.run_paused_default").to_string(),
            )));
        }
        if cancelled {
            return Some(Self::Cancelled(
                detail
                    .map(str::to_owned)
                    .unwrap_or_else(|| rust_i18n::t!("ai.run_cancelled").to_string()),
            ));
        }
        detail.map(|text| Self::Error(text.to_owned()))
    }
}

/// 由父视图单向注入的消息流运行态元信息快照（不含消息列表深拷贝）。
pub(in crate::app::ai) struct MessageStreamSnapshot {
    pub(in crate::app::ai) is_running: bool,
    pub(in crate::app::ai) run_started_at: Option<Instant>,
    pub(in crate::app::ai) active_stage: Option<AiRunStage>,
    pub(in crate::app::ai) run_state: Option<AiRunState>,
    pub(in crate::app::ai) status_banner: Option<AiStatusBanner>,
    pub(in crate::app::ai) copied_key: Option<String>,
    pub(in crate::app::ai) has_active_terminal: bool,
    pub(in crate::app::ai) active_acp: Option<(String, String)>,
    pub(in crate::app::ai) managed_tasks: Vec<UiManagedTask>,
    pub(in crate::app::ai) conversation_title: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::AiStatusBanner;

    #[test]
    fn status_banner_resolves_error_cancelled_and_paused_distinctly() {
        assert_eq!(AiStatusBanner::resolve(None, false, false), None);
        assert_eq!(
            AiStatusBanner::resolve(Some("连接失败"), false, false),
            Some(AiStatusBanner::Error("连接失败".to_owned()))
        );
        assert!(matches!(
            AiStatusBanner::resolve(None, false, true),
            Some(AiStatusBanner::Cancelled(text)) if !text.trim().is_empty()
        ));
        assert_eq!(
            AiStatusBanner::resolve(Some("用户停止"), false, true),
            Some(AiStatusBanner::Cancelled("用户停止".to_owned()))
        );
        assert_eq!(
            AiStatusBanner::resolve(Some("已达到轮次上限"), true, false),
            Some(AiStatusBanner::Paused("已达到轮次上限".to_owned()))
        );
        assert!(matches!(
            AiStatusBanner::resolve(None, true, false),
            Some(AiStatusBanner::Paused(text)) if !text.trim().is_empty()
        ));
    }
}
