//! AI 会话长期目标表单状态：输入框初始化、目标快照回填与草稿校验。

use gpui_kit::component::input::InputState;
use gpui_kit::*;
use transom_core::{AiGoal, AiGoalDraft};

/// 目标抽屉的独立表单状态。
pub(in crate::app::ai) struct GoalFormState {
    pub(in crate::app::ai) title_input: Entity<InputState>,
    pub(in crate::app::ai) outcome_input: Entity<InputState>,
    pub(in crate::app::ai) constraints_input: Entity<InputState>,
    pub(in crate::app::ai) criteria_input: Entity<InputState>,
    pub(in crate::app::ai) max_turns_input: Entity<InputState>,
    pub(in crate::app::ai) max_duration_input: Entity<InputState>,
    pub(in crate::app::ai) link_id_input: Entity<InputState>,
    pub(in crate::app::ai) link_title_input: Entity<InputState>,
}

impl GoalFormState {
    /// 创建目标表单输入框集合。
    pub(in crate::app::ai) fn new(
        window: &mut Window,
        cx: &mut Context<crate::app::ai::view::AiAssistantView>,
    ) -> Self {
        let mut make =
            |placeholder: String, cx: &mut Context<'_, crate::app::ai::view::AiAssistantView>| {
                cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
            };
        Self {
            title_input: make(rust_i18n::t!("ai.goal_title_placeholder").to_string(), cx),
            outcome_input: make(rust_i18n::t!("ai.goal_outcome_placeholder").to_string(), cx),
            constraints_input: make(
                rust_i18n::t!("ai.goal_constraints_placeholder").to_string(),
                cx,
            ),
            criteria_input: make(
                rust_i18n::t!("ai.goal_acceptance_placeholder").to_string(),
                cx,
            ),
            max_turns_input: make(
                rust_i18n::t!("ai.goal_max_turns_placeholder").to_string(),
                cx,
            ),
            max_duration_input: make(
                rust_i18n::t!("ai.goal_max_duration_placeholder").to_string(),
                cx,
            ),
            link_id_input: make(rust_i18n::t!("ai.goal_link_id_placeholder").to_string(), cx),
            link_title_input: make(
                rust_i18n::t!("ai.goal_link_title_placeholder").to_string(),
                cx,
            ),
        }
    }

    /// 用当前会话目标快照填充表单；`None` 时清空为新建草稿。
    pub(in crate::app::ai) fn sync_from(
        &self,
        goal: Option<&AiGoal>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let set = |input: &Entity<InputState>, value: String, window: &mut Window, cx: &mut App| {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        };
        set(
            &self.title_input,
            goal.map(|g| g.title.clone()).unwrap_or_default(),
            window,
            cx,
        );
        set(
            &self.outcome_input,
            goal.map(|g| g.expected_outcome.clone()).unwrap_or_default(),
            window,
            cx,
        );
        set(
            &self.constraints_input,
            goal.map(|g| g.constraints.clone()).unwrap_or_default(),
            window,
            cx,
        );
        set(
            &self.criteria_input,
            goal.map(|g| g.acceptance_criteria.clone())
                .unwrap_or_default(),
            window,
            cx,
        );
        set(
            &self.max_turns_input,
            goal.and_then(|g| g.max_turns)
                .map(|limit| limit.to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        set(
            &self.max_duration_input,
            goal.and_then(|g| g.max_duration_secs)
                .map(|limit| limit.to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        set(&self.link_id_input, String::new(), window, cx);
        set(&self.link_title_input, String::new(), window, cx);
    }

    /// 读取并校验目标草稿。
    pub(in crate::app::ai) fn read_draft(&self, cx: &App) -> Result<AiGoalDraft, String> {
        let max_turns = parse_optional_limit(
            &self.max_turns_input.read(cx).value(),
            false,
            rust_i18n::t!("ai.goal_invalid_turns").to_string(),
        )?
        .map(|value| {
            u32::try_from(value).map_err(|_| rust_i18n::t!("ai.goal_invalid_turns").to_string())
        })
        .transpose()?;
        let max_duration = parse_optional_limit(
            &self.max_duration_input.read(cx).value(),
            true,
            rust_i18n::t!("ai.goal_invalid_duration").to_string(),
        )?;
        Ok(AiGoalDraft {
            title: self.title_input.read(cx).value().to_string(),
            expected_outcome: self.outcome_input.read(cx).value().to_string(),
            constraints: self.constraints_input.read(cx).value().to_string(),
            acceptance_criteria: self.criteria_input.read(cx).value().to_string(),
            max_turns,
            max_duration_secs: max_duration,
        })
    }

    /// 读取关联项输入框中的 `(标识, 显示名称)`。
    pub(in crate::app::ai) fn read_link(&self, cx: &App) -> (String, String) {
        (
            self.link_id_input.read(cx).value().trim().to_owned(),
            self.link_title_input.read(cx).value().trim().to_owned(),
        )
    }
}

fn parse_optional_limit(raw: &str, allow_u64: bool, error: String) -> Result<Option<u64>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let parsed = if allow_u64 {
        raw.parse::<u64>().map_err(|_| error.clone())?
    } else {
        raw.parse::<u32>()
            .map(u64::from)
            .map_err(|_| error.clone())?
    };
    if parsed == 0 {
        return Err(error);
    }
    Ok(Some(parsed))
}
