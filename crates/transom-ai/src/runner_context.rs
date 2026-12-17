//! 运行上下文构造：系统提示词（preamble）、压缩触发判断、初始历史准备与上下文占用账本。
//!
//! 设计原理（Why）：将这些纯构造与预算计算从流式运行循环中分离，使 `context_budget_for_run`
//! 与 `run_with_model_factory` 共用同一套压缩后历史与 preamble 组装规则，保证上下文统计
//! 依据与实际发送内容一致；同时避免 runner 单文件继续膨胀。

use std::borrow::Cow;

use crate::compaction::{
    PreambleExtra, SessionPromptContext, build_system_preamble_with_extra,
    compaction_settings_for_window, estimate_tokens, should_compact_history,
};
use crate::context_budget::{ContextBudgetTracker, IMAGE_TOKEN_ESTIMATE, RigContextSeed};
use crate::runner::RunInput;
use crate::tools::estimate_tool_schema_tokens;
use crate::working_state::{CompactHistoryParams, SessionWorkingState, aggressive_compact_history};
use transom_ai_contracts::memory::MemorySnapshot;
use transom_ai_contracts::session::SessionEntry;

/// 判断当前运行是否接近模型上下文上限（计入系统提示词、记忆、工具 Schema、当前提问与图片）。
fn should_compact_for_run(input: &RunInput) -> bool {
    let (system_tokens, memory_tokens) = measure_preamble_breakdown(input, None);
    let tools_tokens = estimate_tool_schema_tokens(&input.tool_ctx);
    let prompt_tokens = estimate_tokens(&input.prompt);
    let image_tokens = IMAGE_TOKEN_ESTIMATE
        .saturating_mul(u32::try_from(input.images_base64.len()).unwrap_or(u32::MAX));
    let extra = system_tokens
        .saturating_add(memory_tokens)
        .saturating_add(tools_tokens)
        .saturating_add(prompt_tokens)
        .saturating_add(image_tokens);
    let refs: Vec<&SessionEntry> = input.history_branch.iter().collect();
    should_compact_history(&refs, input.target.context_window, extra)
}

/// 按 Token 预算决定是否压缩历史分支，并返回实际发送的历史与可选工作状态 Markdown。
pub(crate) fn prepare_initial_history<'a>(
    input: &'a RunInput,
    working_state: &SessionWorkingState,
) -> (Cow<'a, [SessionEntry]>, Option<String>) {
    if should_compact_for_run(input) {
        let settings = compaction_settings_for_window(input.target.context_window);
        if let Some(compacted) = aggressive_compact_history(
            &input.history_branch,
            CompactHistoryParams {
                state: working_state,
                keep_recent_tokens: settings.keep_recent_tokens,
                max_tool_chars: 800,
                overflowed: false,
            },
        ) {
            return (Cow::Owned(compacted), Some(working_state.render_markdown()));
        }
    }
    (Cow::Borrowed(input.history_branch.as_slice()), None)
}

/// 按本次运行真正采用的压缩后历史与系统提示词构造上下文占用账本。
///
/// 与 `run_with_model_factory` 共用同一套 `prepare_initial_history` / preamble 组装
/// 逻辑，保证统计依据与实际发送上下文一致（413 激进重试后 continue 使用同一账本，
/// 总量仍由供应商用量校准）。
pub fn context_budget_for_run(input: &RunInput, tools_tokens: u32) -> ContextBudgetTracker {
    let working_state = SessionWorkingState::from_history(&input.history_branch, &input.prompt);
    let (history, ws_markdown) = prepare_initial_history(input, &working_state);
    let (system_tokens, memory_tokens) = measure_preamble_breakdown(input, ws_markdown.as_deref());
    ContextBudgetTracker::new_rig(RigContextSeed {
        system_tokens,
        memory_tokens,
        tools_tokens,
        context_window: input.target.context_window,
        history: history.as_ref(),
        prompt_images: input.images_base64.len(),
    })
}

/// 根据 [`RunInput`] 与可选的压缩工作状态构造完整的系统提示词（preamble）。
pub fn build_run_preamble(input: &RunInput, working_state_md: Option<&str>) -> String {
    build_run_preamble_with_memory(input, working_state_md, &input.memory)
}

fn build_run_preamble_with_memory(
    input: &RunInput,
    working_state_md: Option<&str>,
    memory: &MemorySnapshot,
) -> String {
    let bulk_ctxs: Vec<SessionPromptContext> = input
        .tool_ctx
        .bulk_hosts
        .iter()
        .map(|h| SessionPromptContext {
            host_name: h.host_name.clone(),
            login: h.login.clone(),
            os_platform: "linux".to_owned(),
            protection: h.protection,
        })
        .collect();
    build_system_preamble_with_extra(
        input
            .tool_ctx
            .locked_session
            .as_ref()
            .map(|s| &s.prompt_ctx),
        memory,
        input.active_skill_prompt.as_deref(),
        &PreambleExtra {
            working_state: working_state_md,
            goal_context: input.goal_context.as_deref(),
            bulk_hosts: &bulk_ctxs,
            response_language: input.response_language.as_deref(),
            available_skills: &input.available_skills,
            plan_mode: input.plan_mode,
            scope: Some(&input.tool_ctx.scope),
        },
    )
}

/// 返回系统提示词与记忆段各自的估算 Token（系统段不含记忆内容及其标题开销）。
pub fn measure_preamble_breakdown(input: &RunInput, working_state_md: Option<&str>) -> (u32, u32) {
    let full = build_run_preamble(input, working_state_md);
    let without_memory =
        build_run_preamble_with_memory(input, working_state_md, &MemorySnapshot::default());
    let system_tokens = estimate_tokens(&without_memory);
    let total_tokens = estimate_tokens(&full);
    let memory_tokens = total_tokens.saturating_sub(system_tokens);
    (system_tokens, memory_tokens)
}
