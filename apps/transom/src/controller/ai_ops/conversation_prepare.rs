//! 运行前的会话准备：新建/加载活动分支，并解析“重新生成回答”复用的用户消息。

use transom_ai::{
    ChatRole, ConversationSummary, SessionEntry, SessionEntryKind, SessionScope, SessionTree,
    ThinkingEffort,
};
use transom_core::AiPromptRequest;
use transom_store::AiStore;
use uuid::Uuid;

use crate::controller::state::ControllerCtx;

/// 准备完成的会话上下文。
pub(super) struct PreparedConversation {
    pub(super) conversation_id: String,
    pub(super) title: String,
    /// 传入模型的历史分支；重新生成时已剔除被复用的用户消息。
    pub(super) history_branch: Vec<SessionEntry>,
    /// 重新生成时复用的用户消息条目；普通提问为 None。
    pub(super) reused_user_entry: Option<SessionEntry>,
}

/// 加载现有对话分支或创建新对话。
///
/// # Errors
/// 会话文件、索引读取失败，或新对话头与索引写入失败时返回
/// [`transom_ai::AiError::StorageFailed`]；调用方必须中止运行，不得静默切换到新对话。
pub(super) async fn prepare_conversation(
    ctx: &ControllerCtx,
    req: &AiPromptRequest,
    scope: &SessionScope,
    model_name: &str,
) -> Result<PreparedConversation, transom_ai::AiError> {
    let store = ctx.ai_store.clone();
    let req = req.clone();
    let scope = scope.clone();
    let model_name = model_name.to_owned();
    tokio::task::spawn_blocking(move || {
        prepare_conversation_blocking(&store, &req, &scope, &model_name)
    })
    .await
    .map_err(|error| transom_ai::AiError::StorageFailed {
        target: "准备 AI 对话任务".to_owned(),
        reason: error.to_string(),
    })?
}

fn prepare_conversation_blocking(
    store: &AiStore,
    req: &AiPromptRequest,
    scope: &SessionScope,
    model_name: &str,
) -> Result<PreparedConversation, transom_ai::AiError> {
    if let Some(conversation_id) = &req.conversation_id {
        let tree = store.load_session_tree(conversation_id).map_err(|err| {
            transom_ai::AiError::StorageFailed {
                target: format!("加载 AI 对话 {conversation_id}"),
                reason: err.to_string(),
            }
        })?;
        let title = store
            .load_index()
            .map_err(|err| transom_ai::AiError::StorageFailed {
                target: "加载 AI 对话索引".to_owned(),
                reason: err.to_string(),
            })?
            .into_iter()
            .find(|item| &item.id == conversation_id)
            .map(|item| item.title)
            .ok_or_else(|| transom_ai::AiError::StorageFailed {
                target: conversation_id.clone(),
                reason: "对话文件存在但索引条目缺失".to_owned(),
            })?;
        return resolve_existing_branch(
            conversation_id.clone(),
            title,
            &tree,
            req.regenerate_from_entry_id.as_deref(),
        );
    }
    if req
        .regenerate_from_entry_id
        .as_deref()
        .is_some_and(|id| !id.trim().is_empty())
    {
        return Err(transom_ai::AiError::StorageFailed {
            target: "重新生成回答".to_owned(),
            reason: "缺少目标对话 ID".to_owned(),
        });
    }

    let conversation_id = format!("chat-{}", Uuid::new_v4());
    let title = short_title(&req.prompt);
    let header = SessionEntry::new(
        None,
        SessionEntryKind::Header {
            title: title.clone(),
            scope: scope.clone(),
            model_id: model_name.to_owned(),
        },
    );
    store.append_session_entry(&conversation_id, &header)?;
    let summary = ConversationSummary {
        id: conversation_id.clone(),
        title: title.clone(),
        scope: scope.clone(),
        model_id: req.model_id.clone(),
        effort: req.effort.as_deref().and_then(ThinkingEffort::parse),
        updated_at: chrono::Utc::now().to_rfc3339(),
        active_leaf_id: Some(header.id.clone()),
        archived: false,
        acp_session: None,
    };
    if let Err(err) = store.upsert_conversation(summary) {
        let cleanup = store.delete_conversation(&conversation_id);
        let reason = match cleanup {
            Ok(()) => err.to_string(),
            Err(cleanup_err) => format!("{err}; 清理未索引对话文件失败: {cleanup_err}"),
        };
        return Err(transom_ai::AiError::StorageFailed {
            target: conversation_id,
            reason,
        });
    }
    Ok(PreparedConversation {
        conversation_id,
        title,
        history_branch: vec![header],
        reused_user_entry: None,
    })
}

fn resolve_existing_branch(
    conversation_id: String,
    title: String,
    tree: &SessionTree,
    regenerate_from_entry_id: Option<&str>,
) -> Result<PreparedConversation, transom_ai::AiError> {
    let Some(target_id) = regenerate_from_entry_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        let history_branch = tree.active_branch().into_iter().cloned().collect();
        return Ok(PreparedConversation {
            conversation_id,
            title,
            history_branch,
            reused_user_entry: None,
        });
    };
    let branch: Vec<SessionEntry> = tree
        .branch_to_entry(target_id)
        .into_iter()
        .cloned()
        .collect();
    let Some(target_idx) = branch.iter().position(|entry| entry.id == target_id) else {
        return Err(transom_ai::AiError::StorageFailed {
            target: format!("重新生成回答 {conversation_id}"),
            reason: format!("目标回复条目 {target_id} 不存在"),
        });
    };
    if !matches!(
        &branch[target_idx].kind,
        SessionEntryKind::Message {
            role: ChatRole::Assistant,
            ..
        }
    ) {
        return Err(transom_ai::AiError::StorageFailed {
            target: format!("重新生成回答 {conversation_id}"),
            reason: "重新生成目标必须是助手回复条目".to_owned(),
        });
    }
    let Some(user_idx) = branch[..target_idx].iter().rposition(|entry| {
        matches!(
            &entry.kind,
            SessionEntryKind::Message {
                role: ChatRole::User,
                ..
            }
        )
    }) else {
        return Err(transom_ai::AiError::StorageFailed {
            target: format!("重新生成回答 {conversation_id}"),
            reason: "未找到该助手回复对应的用户消息".to_owned(),
        });
    };
    let reused_user_entry = branch[user_idx].clone();
    let history_branch = branch[..user_idx].to_vec();
    Ok(PreparedConversation {
        conversation_id,
        title,
        history_branch,
        reused_user_entry: Some(reused_user_entry),
    })
}

/// 从复用的用户消息中提取文本。
pub(super) fn reused_user_text(entry: &SessionEntry) -> Option<&str> {
    match &entry.kind {
        SessionEntryKind::Message {
            role: ChatRole::User,
            text,
            ..
        } => Some(text.as_str()),
        _ => None,
    }
}

/// 从复用用户消息的持久化图片（Data URL）还原请求所需 `(mime, base64)`。
pub(super) fn entry_images_base64(entry: &SessionEntry) -> Vec<(String, String)> {
    let SessionEntryKind::Message { images, .. } = &entry.kind else {
        return Vec::new();
    };
    images
        .iter()
        .filter_map(|raw| decode_image_data_url(raw))
        .collect()
}

fn decode_image_data_url(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("data:") {
        let (meta, data) = rest.split_once(";base64,")?;
        let mime = meta.split(';').next().unwrap_or("image/png").trim();
        if mime.is_empty() || data.is_empty() {
            return None;
        }
        return Some((mime.to_owned(), data.to_owned()));
    }
    Some(("image/png".to_owned(), raw.to_owned()))
}

/// 将请求中的图片编码为可写入会话条目的 Data URL。
pub(super) fn image_data_urls(images: &[(String, String)]) -> Vec<String> {
    images
        .iter()
        .map(|(mime, data)| format!("data:{mime};base64,{data}"))
        .collect()
}

fn short_title(prompt: &str) -> String {
    let trimmed = prompt.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(36).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else if head.is_empty() {
        "新对话".to_owned()
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::{entry_images_base64, resolve_existing_branch, reused_user_text};
    use transom_ai::{ChatRole, SessionEntry, SessionEntryKind, SessionScope, SessionTree};

    fn seed_tree() -> (SessionTree, SessionEntry, SessionEntry) {
        let header = SessionEntry::new(
            None,
            SessionEntryKind::Header {
                title: "测试会话".to_owned(),
                scope: SessionScope::Global,
                model_id: "m".to_owned(),
            },
        );
        let user = SessionEntry::new(
            Some(header.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::User,
                text: "原始问题".to_owned(),
                images: vec!["data:image/png;base64,AAAA".to_owned()],
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        );
        let assistant_a = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 A".to_owned(),
                images: Vec::new(),
                model: Some("m".to_owned()),
                tokens_per_sec: None,
                usage: None,
            },
        );
        let assistant_b = SessionEntry::new(
            Some(user.id.clone()),
            SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: "回答 B".to_owned(),
                images: Vec::new(),
                model: Some("m".to_owned()),
                tokens_per_sec: None,
                usage: None,
            },
        );
        let mut tree = SessionTree::default();
        for entry in [header, user.clone(), assistant_a.clone(), assistant_b] {
            tree.push(entry);
        }
        (tree, user, assistant_a)
    }

    #[test]
    fn regenerate_reuses_user_entry_and_trims_history_prefix() {
        let (tree, user, assistant_a) = seed_tree();
        let resolved = resolve_existing_branch(
            "conv-1".to_owned(),
            "测试会话".to_owned(),
            &tree,
            Some(&assistant_a.id),
        )
        .expect("应解析重新生成分支");
        let reused = resolved.reused_user_entry.expect("应复用用户消息");
        assert_eq!(reused.id, user.id);
        assert_eq!(reused_user_text(&reused), Some("原始问题"));
        assert_eq!(resolved.history_branch.len(), 1);
        assert!(matches!(
            resolved.history_branch[0].kind,
            SessionEntryKind::Header { .. }
        ));
        let images = entry_images_base64(&reused);
        assert_eq!(images, vec![("image/png".to_owned(), "AAAA".to_owned())]);
    }

    #[test]
    fn regenerate_rejects_non_assistant_or_missing_target() {
        let (tree, user, _) = seed_tree();
        assert!(
            resolve_existing_branch("conv-1".to_owned(), "t".to_owned(), &tree, Some(&user.id))
                .is_err()
        );
        assert!(
            resolve_existing_branch("conv-1".to_owned(), "t".to_owned(), &tree, Some("missing"))
                .is_err()
        );
    }
}
