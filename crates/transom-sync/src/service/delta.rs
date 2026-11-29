//! 增量同步变更日志（`change_log`）消费、软删除墓碑应用与冲突登记辅助。

use std::collections::HashSet;

use transom_core::SessionCatalog;
use transom_store::{DEFAULT_TOMBSTONE_RETENTION_MS, SyncConflictInput};

use super::CloudSyncService;

#[derive(Default)]
pub(super) struct PendingDelta {
    pub(super) max_seq: i64,
    pub(super) local_revision: i64,
    pub(super) deleted_sessions: HashSet<String>,
    pub(super) deleted_folders: HashSet<String>,
}

pub(super) fn apply_pending_tombstones(catalog: &mut SessionCatalog, delta: &PendingDelta) {
    if !delta.deleted_sessions.is_empty() {
        catalog
            .sessions
            .retain(|s| !delta.deleted_sessions.contains(&s.id.to_string()));
    }
    if !delta.deleted_folders.is_empty() {
        catalog
            .folders
            .retain(|f| !delta.deleted_folders.contains(&f.id.to_string()));
    }
}

impl CloudSyncService {
    pub(super) async fn load_pending_delta_async(&self) -> PendingDelta {
        let Some(sync_state) = self.sync_state.clone() else {
            return PendingDelta::default();
        };
        tokio::task::spawn_blocking(move || {
            let Ok(meta) = sync_state.meta() else {
                return PendingDelta::default();
            };
            let Ok(changes) = sync_state.list_changes_since(meta.last_pushed_seq, 1000) else {
                return PendingDelta::default();
            };
            let mut max_seq = meta.last_pushed_seq;
            let mut deleted_sessions = HashSet::new();
            let mut deleted_folders = HashSet::new();
            for item in changes {
                max_seq = max_seq.max(item.seq);
                if item.op == "delete" {
                    if item.entity_type == "session" {
                        deleted_sessions.insert(item.entity_id);
                    } else if item.entity_type == "session_folder" {
                        deleted_folders.insert(item.entity_id);
                    }
                } else if item.op == "upsert" {
                    if item.entity_type == "session" {
                        deleted_sessions.remove(&item.entity_id);
                    } else if item.entity_type == "session_folder" {
                        deleted_folders.remove(&item.entity_id);
                    }
                }
            }
            PendingDelta {
                max_seq,
                local_revision: meta.local_revision,
                deleted_sessions,
                deleted_folders,
            }
        })
        .await
        .unwrap_or_default()
    }

    pub(super) async fn has_unpushed_changes_async(&self) -> bool {
        let Some(sync_state) = self.sync_state.clone() else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            let Ok(meta) = sync_state.meta() else {
                return false;
            };
            sync_state
                .list_changes_since(meta.last_pushed_seq, 1)
                .map(|items| !items.is_empty())
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    }

    pub(super) async fn finalize_push_state_async(&self, max_seq: i64, remote_hash: &str) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let cursor = remote_hash.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(err) = sync_state.advance_pushed_seq(max_seq, &cursor) {
                log::warn!("推进同步游标失败: {err}");
            }
            if let Err(err) = sync_state.run_gc(DEFAULT_TOMBSTONE_RETENTION_MS) {
                log::warn!("推送后执行同步变更日志 GC 失败: {err}");
            }
        })
        .await;
    }

    pub(super) async fn record_push_conflict_async(&self, delta: &PendingDelta) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let local_rev = delta.local_revision;
        let _ = tokio::task::spawn_blocking(move || {
            let _ = sync_state.record_conflict(SyncConflictInput {
                id: format!("push-conflict-{}", chrono::Utc::now().timestamp_millis()),
                entity_type: "catalog".to_owned(),
                entity_id: "root".to_owned(),
                local_revision: local_rev,
                remote_revision: local_rev,
                local_json: "{}".to_owned(),
                remote_json: "{}".to_owned(),
            });
        })
        .await;
    }

    pub(super) async fn record_pull_divergence_if_needed(&self, remote_hash: &str) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let remote_hash = remote_hash.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(meta) = sync_state.meta() else {
                return;
            };
            let has_unpushed = sync_state
                .list_changes_since(meta.last_pushed_seq, 1)
                .map(|items| !items.is_empty())
                .unwrap_or(false);
            if has_unpushed && meta.remote_cursor != remote_hash {
                let _ = sync_state.record_conflict(SyncConflictInput {
                    id: format!("pull-diverge-{}", chrono::Utc::now().timestamp_millis()),
                    entity_type: "catalog".to_owned(),
                    entity_id: "root".to_owned(),
                    local_revision: meta.local_revision,
                    remote_revision: 0,
                    local_json: format!("{{\"last_pushed_seq\":{}}}", meta.last_pushed_seq),
                    remote_json: format!("{{\"remote_hash\":\"{remote_hash}\"}}"),
                });
            }
        })
        .await;
    }
}
