//! 进程启动时恢复上次异常中断的 AI 运行检查点。
//!
//! 设计原理（Why）：运行期检查点只描述半截输出与父节点；启动恢复时把部分思考与
//! 正文作为正式会话条目补写（使用由 run_id 派生的确定性条目 ID，重复恢复不会产生
//! 重复消息），追加失败审计锚点并将检查点清理，随后更新对话活动叶节点。

use std::sync::Arc;

use transom_ai::{AiError, ChatRole, RunJournalCheckpoint, SessionEntry, SessionEntryKind};
use transom_store::AiStore;

/// 扫描并恢复所有遗留运行检查点；失败只记录告警，不阻断控制平面启动。
pub(in crate::controller) async fn recover_interrupted_runs(store: Arc<AiStore>) {
    let load_store = store.clone();
    let loaded =
        tokio::task::spawn_blocking(move || load_store.load_pending_run_checkpoints()).await;
    let checkpoints = match loaded {
        Ok(Ok(checkpoints)) => checkpoints,
        Ok(Err(err)) => {
            log::warn!("读取待恢复 AI 运行检查点失败: {err}");
            return;
        }
        Err(err) => {
            log::warn!("读取待恢复 AI 运行检查点任务异常结束: {err}");
            return;
        }
    };
    for checkpoint in checkpoints {
        let store = store.clone();
        let run_id = checkpoint.run_id.clone();
        let conversation_id = checkpoint.conversation_id.clone();
        let result =
            tokio::task::spawn_blocking(move || recover_checkpoint(&store, &checkpoint)).await;
        match result {
            Ok(Ok(true)) => log::info!(
                "已恢复上次异常中断的 AI 运行（run_id: {run_id}，conversation_id: {conversation_id}）"
            ),
            Ok(Ok(false)) => {}
            Ok(Err(err)) => {
                log::warn!("恢复异常中断 AI 运行失败（run_id: {run_id}）: {err}");
            }
            Err(err) => {
                log::warn!("恢复异常中断 AI 运行任务异常结束（run_id: {run_id}）: {err}");
            }
        }
    }
}

fn recover_checkpoint(store: &AiStore, checkpoint: &RunJournalCheckpoint) -> Result<bool, AiError> {
    let conversation_exists = store
        .load_index_arc()?
        .iter()
        .any(|summary| summary.id == checkpoint.conversation_id);
    if !conversation_exists {
        store.remove_run_checkpoint(&checkpoint.run_id)?;
        return Ok(false);
    }
    let timestamp = chrono::Utc::now().to_rfc3339();
    let entries = plan_recovery_entries(checkpoint, &timestamp);
    let final_leaf = entries.last().map(|entry| entry.id.clone());
    store.append_session_entries(&checkpoint.conversation_id, &entries)?;
    store.update_conversation_leaf(&checkpoint.conversation_id, final_leaf, timestamp)?;
    store.remove_run_checkpoint(&checkpoint.run_id)?;
    Ok(true)
}

/// 由检查点构造异常中断恢复条目（确定性 ID 保证重复恢复幂等）。
pub(in crate::controller) fn plan_recovery_entries(
    checkpoint: &RunJournalCheckpoint,
    timestamp: &str,
) -> Vec<SessionEntry> {
    let mut entries = Vec::with_capacity(3);
    let mut parent = checkpoint.parent_entry_id.clone();
    if !checkpoint.reasoning.trim().is_empty() {
        let id = format!("recovered-{}-r", checkpoint.run_id);
        entries.push(SessionEntry {
            id: id.clone(),
            parent_id: parent.clone(),
            timestamp: timestamp.to_owned(),
            kind: SessionEntryKind::Reasoning {
                text: checkpoint.reasoning.clone(),
            },
        });
        parent = Some(id);
    }
    if !checkpoint.text.trim().is_empty() {
        let id = format!("recovered-{}-t", checkpoint.run_id);
        entries.push(SessionEntry {
            id: id.clone(),
            parent_id: parent.clone(),
            timestamp: timestamp.to_owned(),
            kind: SessionEntryKind::Message {
                role: ChatRole::Assistant,
                text: checkpoint.text.clone(),
                images: Vec::new(),
                model: (!checkpoint.model_id.trim().is_empty())
                    .then(|| checkpoint.model_id.clone()),
                tokens_per_sec: None,
                usage: None,
            },
        });
        parent = Some(id);
    }
    let notice_id = format!("recovered-{}-notice", checkpoint.run_id);
    entries.push(SessionEntry {
        id: notice_id.clone(),
        parent_id: parent,
        timestamp: timestamp.to_owned(),
        kind: SessionEntryKind::AuditNotice {
            approved: false,
            label: "上次运行异常中断，已结算为失败并保留部分输出".to_owned(),
            host_label: String::new(),
        },
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::plan_recovery_entries;
    use transom_ai::{RunJournalCheckpoint, SessionEntryKind};

    #[test]
    fn recovery_plan_keeps_partial_text_and_marks_failure() {
        let mut checkpoint =
            RunJournalCheckpoint::new("run-9", "conv-1", "model-a", Some("user-entry".to_owned()));
        checkpoint.append_reasoning("先思考");
        checkpoint.append_text("半截回答");
        let entries = plan_recovery_entries(&checkpoint, "2026-12-17T00:00:00Z");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].parent_id.as_deref(), Some("user-entry"));
        assert!(matches!(
            entries[0].kind,
            SessionEntryKind::Reasoning { .. }
        ));
        assert_eq!(
            entries[1].parent_id.as_deref(),
            Some(entries[0].id.as_str())
        );
        assert!(matches!(
            &entries[1].kind,
            SessionEntryKind::Message { text, .. } if text == "半截回答"
        ));
        assert_eq!(
            entries[2].parent_id.as_deref(),
            Some(entries[1].id.as_str())
        );
        assert!(matches!(
            &entries[2].kind,
            SessionEntryKind::AuditNotice {
                approved: false,
                ..
            }
        ));
    }
    #[test]
    fn recovery_plan_without_partial_output_still_adds_deterministic_failure_notice() {
        let checkpoint = RunJournalCheckpoint::new("run-empty", "conv-1", "model-a", None);
        let entries = plan_recovery_entries(&checkpoint, "2026-12-17T00:00:00Z");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "recovered-run-empty-notice");
        assert!(entries[0].parent_id.is_none());
        assert!(matches!(
            entries[0].kind,
            SessionEntryKind::AuditNotice {
                approved: false,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn startup_recovery_preserves_partial_text_and_removes_journal() {
    use super::recover_interrupted_runs;
    use transom_ai::{ConversationSummary, SessionScope};

    let root = std::env::temp_dir().join(format!("transom-ai-recovery-{}", uuid::Uuid::new_v4()));
    let store = Arc::new(AiStore::with_root(root.clone()));
    store
        .upsert_conversation(ConversationSummary {
            id: "conv-rec".to_owned(),
            title: "恢复测试".to_owned(),
            scope: SessionScope::Global,
            model_id: "model-a".to_owned(),
            effort: None,
            updated_at: "2026-12-17T00:00:00Z".to_owned(),
            active_leaf_id: None,
            archived: false,
            acp_session: None,
        })
        .expect("写入测试对话失败");
    let mut checkpoint = RunJournalCheckpoint::new("run-rec", "conv-rec", "model-a", None);
    checkpoint.append_text("异常退出前的部分回答");
    store
        .save_run_checkpoint(&checkpoint)
        .expect("写入检查点失败");

    recover_interrupted_runs(store.clone()).await;

    let tree = store
        .load_session_tree("conv-rec")
        .expect("读取恢复后的会话失败");
    assert_eq!(tree.all_entries().len(), 2);
    assert!(matches!(
        &tree.all_entries()[0].kind,
        SessionEntryKind::Message { text, .. } if text == "异常退出前的部分回答"
    ));
    assert!(matches!(
        tree.all_entries()[1].kind,
        SessionEntryKind::AuditNotice {
            approved: false,
            ..
        }
    ));
    assert!(
        store
            .load_pending_run_checkpoints()
            .expect("读取检查点失败")
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(root);
}
