//! 运行上下文构造：系统提示词（preamble）、上下文压缩检查点、初始历史与占用账本。
//!
//! 设计原理（Why）：上下文准备必须只有一个入口。自动压缩、手动压缩、模型历史投影、
//! 上下文统计与 preamble 组装都从同一会话分支与同一套 Token 账本派生；压缩结果以正式
//! `Compaction` 检查点（以及保留尾部副本）持久化，保证下一轮、UI 与模型看到同一事实。

use crate::compaction::{
    PreambleExtra, SessionPromptContext, build_system_preamble_with_extra,
    compaction_settings_for_window, estimate_tokens, should_compact_history,
    split_previous_compaction,
};
use crate::context_budget::{
    ContextBudgetTracker, IMAGE_TOKEN_ESTIMATE, RigContextSeed, build_local_compaction_summary,
    context_breakdown_after_compaction_with_retained, latest_context_breakdown,
};
use crate::context_ledger::{find_cut_point, flatten_messages, project_entries};
use crate::runner::RunInput;
use crate::runner_single::summarize_for_compaction_with_cancel;
use crate::tools::estimate_tool_schema_tokens;
use crate::working_state::SessionWorkingState;
use transom_ai_contracts::error::AiError;
use transom_ai_contracts::memory::MemorySnapshot;
use transom_ai_contracts::session::{SessionEntry, SessionEntryKind};
use transom_core::AiContextBreakdownDto;

/// 自动上下文压缩的产物：需追加到会话树的新条目与压缩提示信息。
#[derive(Clone, Debug, Default)]
pub struct PreparedRunContext {
    /// 需要按顺序持久化的新条目（压缩检查点 + 保留尾部副本）；无压缩时为空。
    pub new_entries: Vec<SessionEntry>,
    pub compaction_summary: Option<String>,
    pub context_breakdown: Option<AiContextBreakdownDto>,
}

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

/// 为本次运行准备唯一可信上下文：必要时执行结构化摘要并生成可持久化压缩检查点。
///
/// 调用方负责把返回的 `new_entries` 原子追加到会话存储；`input.history_branch` 会被替换为
/// 压缩后的有效历史（检查点 + 保留尾部副本），`input.working_state_md` 注入最新工作状态。
///
/// # Errors
/// 取消令牌触发时返回 [`AiError::Cancelled`]；模型摘要失败会自动降级为本地结构化摘要，
/// 不中断运行。
pub async fn prepare_run_context(input: &mut RunInput) -> Result<PreparedRunContext, AiError> {
    if !should_compact_for_run(input) {
        return Ok(PreparedRunContext::default());
    }
    let refs: Vec<&SessionEntry> = input.history_branch.iter().collect();
    let (previous_summary, after_previous) = split_previous_compaction(&refs);
    let projected = project_entries(after_previous.iter().copied());
    if projected.is_empty() {
        return Ok(PreparedRunContext::default());
    }
    let settings = compaction_settings_for_window(input.target.context_window);
    let cut = find_cut_point(&projected, settings.keep_recent_tokens, false);
    if cut == 0 {
        return Ok(PreparedRunContext::default());
    }
    let cut_original = projected
        .get(cut)
        .map(|entry| entry.entry_index)
        .unwrap_or(after_previous.len());
    if cut_original == 0 {
        return Ok(PreparedRunContext::default());
    }
    let to_summarize = &after_previous[..cut_original];
    let tail = &after_previous[cut_original..];
    let working_state = SessionWorkingState::from_entry_refs(&refs, &input.prompt);
    let working_state_md = working_state.render_markdown();

    let transcript_projection = project_entries(to_summarize.iter().copied());
    let transcript_messages = flatten_messages(&transcript_projection);
    let transcript = rig_memory::serialize_conversation(&transcript_messages);
    let summary = match summarize_for_compaction_with_cancel(
        &input.target,
        &transcript,
        "",
        previous_summary,
        &input.cancel,
    )
    .await
    {
        Ok(summary) => summary,
        Err(AiError::Cancelled) => return Err(AiError::Cancelled),
        Err(err) => {
            log::warn!("自动上下文压缩模型摘要失败，降级为本地结构化摘要: {err}");
            fallback_summary(to_summarize, previous_summary, &working_state_md)
        }
    };

    let previous_breakdown = latest_context_breakdown(&input.history_branch);
    let breakdown = context_breakdown_after_compaction_with_retained(
        previous_breakdown,
        &summary,
        tail.iter().copied(),
        input.target.context_window,
    );
    let first_kept_entry_id = tail
        .first()
        .map(|entry| entry.id.clone())
        .unwrap_or_default();
    let parent_id = input.history_branch.last().map(|entry| entry.id.clone());
    let compaction_entry = SessionEntry::new(
        parent_id,
        SessionEntryKind::Compaction {
            summary: summary.clone(),
            first_kept_entry_id,
            context_breakdown: Some(breakdown.clone()),
        },
    );
    let new_entries = vec![compaction_entry.clone()];
    input.history_branch.push(compaction_entry);
    input.working_state_md = Some(working_state_md);

    Ok(PreparedRunContext {
        new_entries,
        compaction_summary: Some(summary),
        context_breakdown: Some(breakdown),
    })
}

fn fallback_summary(
    to_summarize: &[&SessionEntry],
    previous_summary: Option<&str>,
    working_state_md: &str,
) -> String {
    let local = build_local_compaction_summary(to_summarize, "");
    let mut parts = Vec::new();
    if let Some(previous) = previous_summary
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        parts.push(format!("## 此前摘要\n{previous}"));
    }
    if !working_state_md.trim().is_empty() {
        parts.push(format!("## 当前工作状态\n{working_state_md}"));
    }
    parts.push(format!("## 本地最近记录摘要\n{local}"));
    parts.join("\n\n")
}

/// 按本次运行真正采用的压缩后历史与系统提示词构造上下文占用账本。
pub fn context_budget_for_run(input: &RunInput, tools_tokens: u32) -> ContextBudgetTracker {
    let (system_tokens, memory_tokens) =
        measure_preamble_breakdown(input, input.working_state_md.as_deref());
    ContextBudgetTracker::new_rig(RigContextSeed {
        system_tokens,
        memory_tokens,
        tools_tokens,
        context_window: input.target.context_window,
        history: input.history_branch.as_slice(),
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

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::time::Duration;

    use parking_lot::{Mutex, RwLock};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;
    use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
    use transom_ai_contracts::config::{ModelTarget, ProviderProtocol};
    use transom_ai_contracts::policy::ExecutionMode;
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};
    use transom_ai_contracts::thinking::{ThinkingEffort, ThinkingSwitch};

    use super::prepare_run_context;
    use crate::runner::RunInput;
    use crate::runner_supervisor::RunLimits;
    use crate::tools::ToolRuntimeContext;
    use transom_ai_contracts::session::SessionScope;

    #[tokio::test]
    async fn auto_compaction_persists_checkpoint_and_keeps_tail_when_summary_model_unavailable() {
        let history: Vec<SessionEntry> = (0..12)
            .map(|idx| {
                SessionEntry::new(
                    None,
                    SessionEntryKind::Message {
                        role: ChatRole::User,
                        text: format!("第 {idx} 条历史 {}", "中".repeat(180)),
                        images: Vec::new(),
                        model: None,
                        tokens_per_sec: None,
                        usage: None,
                    },
                )
            })
            .collect();
        let (events, _rx) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let tool_events = events.clone();
        let mut input = RunInput {
            target: ModelTarget {
                protocol: ProviderProtocol::OpenAi,
                base_url: "http://127.0.0.1:1".to_owned(),
                api_key: "test".to_owned(),
                model: "test-model".to_owned(),
                vision: false,
                effort: Some(ThinkingEffort::Low),
                thinking_switch: ThinkingSwitch::default(),
                max_tokens: None,
                context_window: 512,
            },
            session_cache_key: "conv-compact".to_owned(),
            prompt: "继续排查问题".to_owned(),
            images_base64: Vec::new(),
            history_branch: history,
            working_state_md: None,
            limits: RunLimits::default(),
            memory: Default::default(),
            active_skill_prompt: None,
            goal_context: None,
            available_skills: Vec::new(),
            response_language: None,
            execution_mode: Arc::new(RwLock::new(ExecutionMode::Manual)),
            plan_mode: false,
            exec_policy_rules: Vec::new(),
            approval_scope: ApprovalScope::global("conv-compact"),
            approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::new())),
            hook_executor: None,
            max_turns: 1,
            tool_ctx: ToolRuntimeContext::minimal(
                SessionScope::Global,
                tool_events,
                cancel.clone(),
            ),
            events,
            cancel,
            steer_queue: Arc::new(Mutex::new(VecDeque::new())),
        };
        let prepared =
            tokio::time::timeout(Duration::from_secs(5), prepare_run_context(&mut input))
                .await
                .expect("自动压缩准备不应挂起")
                .expect("自动压缩应成功退回本地摘要");
        assert_eq!(prepared.new_entries.len(), 1);
        assert!(matches!(
            prepared.new_entries[0].kind,
            SessionEntryKind::Compaction { .. }
        ));
        assert_eq!(
            input.history_branch.last().map(|entry| entry.id.clone()),
            prepared.new_entries.last().map(|entry| entry.id.clone())
        );
        let refs: Vec<&SessionEntry> = input.history_branch.iter().collect();
        let effective = crate::compaction::entries_since_last_compaction(&refs);
        assert!(effective.len() > 1, "摘要后应保留尾部记录供模型上下文使用");
        assert!(input.working_state_md.is_some());
        assert!(prepared.context_breakdown.is_some());
        let summary = prepared.compaction_summary.expect("应返回压缩摘要");
        assert!(!summary.trim().is_empty());
    }
}
