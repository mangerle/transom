//! 增量同步变更日志（`change_log`）消费、软删除墓碑应用与冲突登记辅助。

use std::collections::HashSet;

use serde::Serialize;
use transom_core::SessionCatalog;
use transom_store::{
    CATALOG_SYNC_ENTITY_TYPES, DEFAULT_TOMBSTONE_RETENTION_MS, SyncConflictInput,
    SyncStateRepository,
};

use super::CloudSyncService;

/// 单页拉取的 `change_log` 上限，循环分页读取直至读完待推送变更。
const CHANGE_PAGE_LIMIT: usize = 500;

#[derive(Default)]
pub(super) struct PendingDelta {
    pub(super) max_seq: i64,
    pub(super) local_revision: i64,
    pub(super) deleted_sessions: HashSet<String>,
    pub(super) deleted_folders: HashSet<String>,
    pub(super) upserted_sessions: HashSet<String>,
    pub(super) upserted_folders: HashSet<String>,
    pub(super) extras_changed: bool,
}

#[derive(Serialize)]
struct PushConflictSnapshot<'a> {
    local_revision: i64,
    max_seq: i64,
    upserted_sessions: Vec<&'a str>,
    deleted_sessions: Vec<&'a str>,
    upserted_folders: Vec<&'a str>,
    deleted_folders: Vec<&'a str>,
    extras_changed: bool,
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

fn collect_pending_delta(sync_state: &dyn SyncStateRepository) -> Result<PendingDelta, String> {
    let meta = sync_state.meta().map_err(|err| err.to_string())?;
    let mut cursor = meta.last_pushed_seq;
    let mut delta = PendingDelta {
        max_seq: meta.last_pushed_seq,
        local_revision: meta.local_revision,
        ..PendingDelta::default()
    };

    loop {
        let batch = sync_state
            .list_changes_since_scoped(cursor, CATALOG_SYNC_ENTITY_TYPES, CHANGE_PAGE_LIMIT)
            .map_err(|err| err.to_string())?;
        if batch.is_empty() {
            break;
        }
        let batch_len = batch.len();
        for item in batch {
            cursor = cursor.max(item.seq);
            delta.max_seq = delta.max_seq.max(item.seq);
            apply_change_record(&mut delta, &item.entity_type, &item.entity_id, &item.op);
        }
        if batch_len < CHANGE_PAGE_LIMIT {
            break;
        }
    }
    Ok(delta)
}

fn apply_change_record(delta: &mut PendingDelta, entity_type: &str, entity_id: &str, op: &str) {
    match (entity_type, op) {
        ("session", "delete") => {
            delta.upserted_sessions.remove(entity_id);
            delta.deleted_sessions.insert(entity_id.to_owned());
        }
        ("session", "upsert") => {
            delta.deleted_sessions.remove(entity_id);
            delta.upserted_sessions.insert(entity_id.to_owned());
        }
        ("session_folder", "delete") => {
            delta.upserted_folders.remove(entity_id);
            delta.deleted_folders.insert(entity_id.to_owned());
        }
        ("session_folder", "upsert") => {
            delta.deleted_folders.remove(entity_id);
            delta.upserted_folders.insert(entity_id.to_owned());
        }
        ("catalog_extras", _) => {
            delta.extras_changed = true;
        }
        _ => {}
    }
}

impl CloudSyncService {
    pub(super) async fn load_pending_delta_async(&self) -> PendingDelta {
        let Some(sync_state) = self.sync_state.clone() else {
            return PendingDelta::default();
        };
        match tokio::task::spawn_blocking(move || collect_pending_delta(sync_state.as_ref())).await
        {
            Ok(Ok(delta)) => delta,
            Ok(Err(err)) => {
                log::warn!("读取待同步增量变更日志失败: {err}");
                PendingDelta::default()
            }
            Err(err) => {
                log::warn!("读取待同步增量变更任务异常: {err}");
                PendingDelta::default()
            }
        }
    }

    pub(super) async fn has_unpushed_changes_async(&self) -> bool {
        let Some(sync_state) = self.sync_state.clone() else {
            return false;
        };
        match tokio::task::spawn_blocking(move || {
            let meta = sync_state.meta()?;
            sync_state
                .list_changes_since_scoped(meta.last_pushed_seq, CATALOG_SYNC_ENTITY_TYPES, 1)
                .map(|items| !items.is_empty())
        })
        .await
        {
            Ok(Ok(has)) => has,
            Ok(Err(err)) => {
                log::warn!("检查未推送同步变更失败: {err}");
                false
            }
            Err(err) => {
                log::warn!("检查未推送同步变更任务异常: {err}");
                false
            }
        }
    }

    pub(super) async fn finalize_push_state_async(&self, max_seq: i64, remote_hash: &str) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let cursor = remote_hash.to_owned();
        if let Err(err) = tokio::task::spawn_blocking(move || {
            if let Err(err) = sync_state.advance_pushed_seq(max_seq, &cursor) {
                log::warn!("推进同步游标失败: {err}");
            }
            if let Err(err) =
                sync_state.run_gc(DEFAULT_TOMBSTONE_RETENTION_MS, CATALOG_SYNC_ENTITY_TYPES)
            {
                log::warn!("推送后执行同步变更日志 GC 失败: {err}");
            }
        })
        .await
        {
            log::warn!("更新同步推送游标任务异常: {err}");
        }
    }

    pub(super) async fn record_push_conflict_async(&self, delta: &PendingDelta) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let mut upserted_sessions: Vec<&str> =
            delta.upserted_sessions.iter().map(String::as_str).collect();
        upserted_sessions.sort_unstable();
        let mut deleted_sessions: Vec<&str> =
            delta.deleted_sessions.iter().map(String::as_str).collect();
        deleted_sessions.sort_unstable();
        let mut upserted_folders: Vec<&str> =
            delta.upserted_folders.iter().map(String::as_str).collect();
        upserted_folders.sort_unstable();
        let mut deleted_folders: Vec<&str> =
            delta.deleted_folders.iter().map(String::as_str).collect();
        deleted_folders.sort_unstable();

        let local_json = serde_json::to_string(&PushConflictSnapshot {
            local_revision: delta.local_revision,
            max_seq: delta.max_seq,
            upserted_sessions,
            deleted_sessions,
            upserted_folders,
            deleted_folders,
            extras_changed: delta.extras_changed,
        })
        .unwrap_or_else(|_| "{}".to_owned());

        let local_rev = delta.local_revision;
        if let Err(err) = tokio::task::spawn_blocking(move || {
            if let Err(err) = sync_state.record_conflict(SyncConflictInput {
                id: format!("push-conflict-{}", chrono::Utc::now().timestamp_millis()),
                entity_type: "catalog".to_owned(),
                entity_id: "root".to_owned(),
                local_revision: local_rev,
                remote_revision: local_rev,
                local_json,
                remote_json: "{\"reason\":\"if_match_conflict\"}".to_owned(),
            }) {
                log::warn!("记录云同步推送冲突失败: {err}");
            }
        })
        .await
        {
            log::warn!("记录云同步推送冲突任务异常: {err}");
        }
    }

    pub(super) async fn record_pull_divergence_if_needed(&self, remote_hash: &str) {
        let Some(sync_state) = self.sync_state.clone() else {
            return;
        };
        let remote_hash = remote_hash.to_owned();
        if let Err(err) = tokio::task::spawn_blocking(move || {
            let delta = match collect_pending_delta(sync_state.as_ref()) {
                Ok(d) => d,
                Err(err) => {
                    log::warn!("拉取分歧检查读取增量变更失败: {err}");
                    return;
                }
            };
            let meta = match sync_state.meta() {
                Ok(m) => m,
                Err(err) => {
                    log::warn!("拉取分歧检查读取同步元数据失败: {err}");
                    return;
                }
            };
            let has_unpushed = !delta.upserted_sessions.is_empty()
                || !delta.deleted_sessions.is_empty()
                || !delta.upserted_folders.is_empty()
                || !delta.deleted_folders.is_empty()
                || delta.extras_changed;
            if has_unpushed && meta.remote_cursor != remote_hash {
                let local_json = serde_json::json!({
                    "last_pushed_seq": meta.last_pushed_seq,
                    "pending_max_seq": delta.max_seq,
                    "upserted_sessions": delta.upserted_sessions.len(),
                    "deleted_sessions": delta.deleted_sessions.len(),
                    "upserted_folders": delta.upserted_folders.len(),
                    "deleted_folders": delta.deleted_folders.len(),
                })
                .to_string();
                if let Err(err) = sync_state.record_conflict(SyncConflictInput {
                    id: format!("pull-diverge-{}", chrono::Utc::now().timestamp_millis()),
                    entity_type: "catalog".to_owned(),
                    entity_id: "root".to_owned(),
                    local_revision: meta.local_revision,
                    remote_revision: 0,
                    local_json,
                    remote_json: format!("{{\"remote_hash\":\"{remote_hash}\"}}"),
                }) {
                    log::warn!("记录拉取分歧冲突失败: {err}");
                }
            }
        })
        .await
        {
            log::warn!("记录拉取分歧任务异常: {err}");
        }
    }
}
