//! 手动上下文压缩（`/compact [保留重点]`）处理模块。
//!
//! 设计原理（Why）：
//! - 优先调用当前配置的默认大模型生成高质量语义摘要并突出用户的保留重点；
//! - 若未配置模型、凭证缺失或接口调用失败，平滑降级为本地结构化压缩摘要，确保 `/compact` 永不阻塞失败。

use std::sync::Arc;

use transom_ai::{
    AiSettings, SessionEntry, SessionEntryKind, build_compaction_transcript,
    build_compaction_working_state_hint, build_local_compaction_summary, split_previous_compaction,
    summarize_for_compaction,
};
use transom_core::{AiAppEvent, AiContextBreakdownDto, AppEvent, SecretStore};
use transom_store::AiStore;

use super::AiConfigService;
use super::credentials::load_provider_api_key;

pub(super) fn spawn_compact_conversation(
    ai_set: &mut tokio::task::JoinSet<()>,
    store: Arc<AiStore>,
    ai_config: Arc<AiConfigService>,
    secret_store: Arc<dyn SecretStore>,
    event_tx: flume::Sender<AppEvent>,
    conversation_id: String,
    focus_instructions: String,
) {
    ai_set.spawn(async move {
        let load_store = store.clone();
        let load_conversation = conversation_id.clone();
        let tree = match tokio::task::spawn_blocking(move || {
            load_store.load_session_tree(&load_conversation)
        })
        .await
        {
            Ok(Ok(tree)) => tree,
            Ok(Err(error)) => {
                log::warn!("读取待压缩 AI 会话失败: {error}");
                return;
            }
            Err(error) => {
                log::warn!("读取待压缩 AI 会话任务异常: {error}");
                return;
            }
        };
        let branch: Vec<&SessionEntry> = tree.active_branch();
        let first_kept = branch.last().map(|e| e.id.clone()).unwrap_or_default();
        let previous_summary = split_previous_compaction(&branch).0.map(str::to_owned);
        let local_fallback =
            fallback_compaction_summary(&branch, &focus_instructions, previous_summary.as_deref());
        let settings = ai_config.snapshot();
        let summary = try_llm_summary(
            store.clone(),
            secret_store,
            &settings,
            &branch,
            &focus_instructions,
        )
        .await
        .unwrap_or(local_fallback);

        let previous_breakdown = latest_context_breakdown(&branch).cloned();
        let fallback_window = settings
            .acp_agents
            .iter()
            .find(|agent| settings.active_acp_agent_id.as_deref() == Some(agent.id.as_str()))
            .map(|agent| agent.context_window)
            .unwrap_or_else(|| {
                settings
                    .resolve_model("")
                    .and_then(|(_, model)| model.context_window)
                    .unwrap_or(128_000)
            });
        let context_breakdown = transom_ai::context_breakdown_after_compaction(
            previous_breakdown.as_ref(),
            &summary,
            fallback_window,
        );
        let parent_id = tree.active_leaf_id().map(str::to_owned);
        let entry = SessionEntry::new(
            parent_id,
            SessionEntryKind::Compaction {
                summary: summary.clone(),
                first_kept_entry_id: first_kept,
                context_breakdown: Some(context_breakdown.clone()),
            },
        );
        let conv_id_write = conversation_id.clone();
        let store_write = store.clone();
        let leaf_id = entry.id.clone();
        let append_res = tokio::task::spawn_blocking(move || {
            store_write.append_session_entry(&conv_id_write, &entry)?;
            let now = chrono::Utc::now().to_rfc3339();
            store_write.update_conversation_leaf(&conv_id_write, Some(leaf_id), now)?;
            Ok::<(), transom_ai::AiError>(())
        })
        .await;
        match append_res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                log::warn!("追加上下文压缩节点失败: {err}");
                return;
            }
            Err(err) => {
                log::warn!("上下文压缩落盘任务异常: {err}");
                return;
            }
        }
        if let Err(error) = event_tx
            .send_async(AppEvent::Ai(Box::new(AiAppEvent::ContextCompacted {
                conversation_id,
                summary,
                context_breakdown: Some(context_breakdown),
            })))
            .await
        {
            log::warn!("发送上下文压缩完成事件失败: {error}");
        }
    });
}

/// 从当前分支最近一条带上下文快照的助手消息或压缩节点读取压缩前统计。
fn latest_context_breakdown<'a>(branch: &[&'a SessionEntry]) -> Option<&'a AiContextBreakdownDto> {
    branch.iter().rev().find_map(|entry| match &entry.kind {
        SessionEntryKind::Message {
            usage: Some(usage), ..
        } => usage.context_breakdown.as_ref(),
        SessionEntryKind::Compaction {
            context_breakdown, ..
        } => context_breakdown.as_ref(),
        _ => None,
    })
}

/// 本地降级摘要：保留最近记录摘要，并在存在历史压缩摘要时合并保留旧摘要信息。
fn fallback_compaction_summary(
    entries: &[&SessionEntry],
    focus: &str,
    previous_summary: Option<&str>,
) -> String {
    let local = build_local_compaction_summary(entries, focus);
    match previous_summary
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        Some(previous) => format!("## 此前摘要\n{previous}\n\n## 本地最近记录摘要\n{local}"),
        None => local,
    }
}

async fn try_llm_summary(
    store: Arc<AiStore>,
    secret_store: Arc<dyn SecretStore>,
    settings: &AiSettings,
    entries: &[&SessionEntry],
    focus: &str,
) -> Option<String> {
    let (provider, model_cfg) = settings.resolve_model("")?;
    let provider_id = provider.id.clone();
    let model_id = model_cfg.id.clone();
    let api_key = load_provider_api_key(store, secret_store, provider_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let target = settings.build_target(&model_id, None, api_key).ok()?;
    let previous_summary = split_previous_compaction(entries).0;
    let transcript = build_compaction_transcript(entries);
    let transcript = if transcript.trim().is_empty() {
        build_local_compaction_summary(entries, focus)
    } else {
        transcript
    };
    let working_state = build_compaction_working_state_hint(entries);
    let transcript = if working_state.trim().is_empty() {
        transcript
    } else {
        format!("{transcript}\n\n<working-state>\n{working_state}\n</working-state>")
    };
    summarize_for_compaction(&target, &transcript, focus, previous_summary)
        .await
        .ok()
}
