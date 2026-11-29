//! 冷启动一次性旧数据迁移：将存量 JSON/JSONL 文件平滑导入 SQLite 并保留 `.migrated` 备份。

use std::fs;
use std::path::Path;

use serde::Deserialize;
use transom_ai_contracts::{AiSettings, CheckpointManifest, ConversationSummary, SessionTree};
use transom_api::ApiProjectStore as _;
use transom_core::{
    GitProjectStore as _, HistoryStore as _, HostKeyInfo, KnownHostsStore as _, SessionStore as _,
    SettingsStore as _,
};

use super::{
    SqliteApiProjectStore, SqliteGitProjectStore, SqliteHistoryStore, SqliteKnownHostsStore,
    SqliteSessionStore, SqliteSettingsStore, SqliteSyncHistoryStore,
};
use crate::db::DbHandle;
use crate::{
    AiStore, JsonApiProjectStore, JsonGitProjectStore, JsonHistoryStore, JsonKnownHostsStore,
    JsonSessionStore, JsonSettingsStore, SyncHistoryEntry, SyncHistoryRepository as _,
};

/// 检查旧版 JSON/JSONL 文件并一次性导入 SQLite（幂等，导入后将旧文件重命名为 `.migrated`）。
pub(crate) fn migrate_legacy_files_if_needed(config_root: &Path, db: &DbHandle, ai_store: &AiStore) {
    migrate_known_hosts(config_root, db);
    migrate_sessions(config_root, db);
    migrate_settings(config_root, db);
    migrate_history(config_root, db);
    migrate_git_projects(config_root, db);
    migrate_api_projects(config_root, db);
    migrate_sync_history(config_root, db);
    migrate_ai_data(config_root, db, ai_store);
}

fn mark_migrated(path: &Path) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let backup = path.with_file_name(format!("{name}.migrated"));
    if let Err(err) = fs::rename(path, &backup) {
        log::warn!(
            "重命名已迁移旧存储文件失败（{} -> {}）: {err}",
            path.display(),
            backup.display()
        );
    }
}

fn table_is_empty(db: &DbHandle, table: &str) -> bool {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    db.read(|conn| {
        conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
    })
    .unwrap_or(0)
        == 0
}

fn migrate_known_hosts(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("known_hosts.json");
    if !path.is_file() || !table_is_empty(db, "known_hosts") {
        return;
    }
    if let Ok(legacy) = JsonKnownHostsStore::new(&path)
        && let Ok(records) = legacy.list()
    {
        let target = SqliteKnownHostsStore::new(db.clone());
        for rec in records {
            let info = HostKeyInfo::new(rec.algorithm, rec.fingerprint, rec.public_key);
            if let Err(err) = target.record(&rec.host, rec.port, &info) {
                log::warn!("迁移 known_hosts 记录失败: {err}");
                return;
            }
        }
        mark_migrated(&path);
        log::info!("已将 known_hosts.json 迁移至 SQLite");
    }
}

fn migrate_sessions(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("sessions.json");
    if !path.is_file() || !table_is_empty(db, "sessions") || !table_is_empty(db, "session_folders")
    {
        return;
    }
    let legacy = JsonSessionStore::new(&path);
    match legacy.load() {
        Ok(catalog) => {
            let target = SqliteSessionStore::new(db.clone());
            if let Err(err) = target.save(&catalog) {
                log::warn!("迁移 sessions.json 至 SQLite 失败: {err}");
                return;
            }
            mark_migrated(&path);
            log::info!("已将 sessions.json 迁移至 SQLite");
        }
        Err(err) => log::warn!("读取旧 sessions.json 失败，跳过自动迁移: {err}"),
    }
}

fn migrate_settings(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("settings.json");
    if !path.is_file() || !table_is_empty(db, "app_settings") {
        return;
    }
    let legacy = JsonSettingsStore::new(&path);
    match legacy.load() {
        Ok(settings) => {
            let target = SqliteSettingsStore::new(db.clone());
            if let Err(err) = target.save(&settings) {
                log::warn!("迁移 settings.json 至 SQLite 失败: {err}");
                return;
            }
            mark_migrated(&path);
            log::info!("已将 settings.json 迁移至 SQLite");
        }
        Err(err) => log::warn!("读取旧 settings.json 失败，跳过自动迁移: {err}"),
    }
}

fn migrate_history(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("history.json");
    if !path.is_file() || !table_is_empty(db, "command_history") {
        return;
    }
    let cmds = JsonHistoryStore::new(&path).load();
    let target = SqliteHistoryStore::new(db.clone());
    if let Err(err) = target.save(&cmds) {
        log::warn!("迁移 history.json 至 SQLite 失败: {err}");
        return;
    }
    mark_migrated(&path);
}

fn migrate_git_projects(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("git_projects.json");
    if !path.is_file() || !table_is_empty(db, "git_projects") {
        return;
    }
    if let Ok(registry) = JsonGitProjectStore::new(&path).load() {
        let target = SqliteGitProjectStore::new(db.clone());
        if let Err(err) = target.save(&registry) {
            log::warn!("迁移 git_projects.json 至 SQLite 失败: {err}");
            return;
        }
        mark_migrated(&path);
    }
}

fn migrate_api_projects(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("api_projects.json");
    if !path.is_file() || !table_is_empty(db, "api_projects") {
        return;
    }
    if let Ok(registry) = JsonApiProjectStore::new(&path).load() {
        let target = SqliteApiProjectStore::new(db.clone());
        if let Err(err) = target.save(&registry) {
            log::warn!("迁移 api_projects.json 至 SQLite 失败: {err}");
            return;
        }
        mark_migrated(&path);
    }
}

fn migrate_sync_history(config_root: &Path, db: &DbHandle) {
    let path = config_root.join("cloud-sync-history.jsonl");
    if !path.is_file() || !table_is_empty(db, "sync_history") {
        return;
    }
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let target = SqliteSyncHistoryStore::new(db.clone());
    for line in raw.lines() {
        if let Ok(entry) = serde_json::from_str::<SyncHistoryEntry>(line) {
            target.append(entry);
        }
    }
    mark_migrated(&path);
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum LegacyIndexOp {
    Upsert {
        summary: ConversationSummary,
    },
    UpdateLeaf {
        conversation_id: String,
        active_leaf_id: Option<String>,
        updated_at: String,
    },
    SetArchived {
        conversation_id: String,
        archived: bool,
    },
    Rename {
        conversation_id: String,
        title: String,
    },
    Delete {
        conversation_id: String,
    },
}

#[derive(Deserialize)]
struct LegacyUsageTotals {
    #[serde(default)]
    day_key: String,
    #[serde(default)]
    today_tokens: u64,
    #[serde(default)]
    month_key: String,
    #[serde(default)]
    month_tokens: u64,
}

fn migrate_ai_data(config_root: &Path, db: &DbHandle, ai_store: &AiStore) {
    let ai_root = config_root.join("ai");
    let config_path = ai_root.join("config.json");
    if config_path.is_file()
        && let Ok(text) = fs::read_to_string(&config_path)
        && let Ok(settings) = serde_json::from_str::<AiSettings>(&text)
        && ai_store.save_settings(&settings).is_ok()
    {
        mark_migrated(&config_path);
    }

    let index_path = ai_root.join("index.json");
    if index_path.is_file()
        && let Ok(text) = fs::read_to_string(&index_path)
        && let Ok(list) = serde_json::from_str::<Vec<ConversationSummary>>(&text)
    {
        for summary in list {
            let _ = ai_store.upsert_conversation(summary);
        }
        mark_migrated(&index_path);
    }

    let ops_path = ai_root.join("index.ops.jsonl");
    if ops_path.is_file()
        && let Ok(text) = fs::read_to_string(&ops_path)
    {
        for line in text.lines() {
            let Ok(op) = serde_json::from_str::<LegacyIndexOp>(line) else {
                continue;
            };
            match op {
                LegacyIndexOp::Upsert { summary } => {
                    let _ = ai_store.upsert_conversation(summary);
                }
                LegacyIndexOp::UpdateLeaf {
                    conversation_id,
                    active_leaf_id,
                    updated_at,
                } => {
                    let _ = ai_store.update_conversation_leaf(
                        &conversation_id,
                        active_leaf_id,
                        updated_at,
                    );
                }
                LegacyIndexOp::SetArchived {
                    conversation_id,
                    archived,
                } => {
                    let _ = ai_store.set_conversation_archived(&conversation_id, archived);
                }
                LegacyIndexOp::Rename {
                    conversation_id,
                    title,
                } => {
                    let _ = ai_store.rename_conversation(&conversation_id, &title);
                }
                LegacyIndexOp::Delete { conversation_id } => {
                    let _ = ai_store.delete_conversation(&conversation_id);
                }
            }
        }
        mark_migrated(&ops_path);
    }

    let usage_path = ai_root.join("usage_totals.json");
    if usage_path.is_file()
        && table_is_empty(db, "ai_usage_totals")
        && let Ok(text) = fs::read_to_string(&usage_path)
        && let Ok(totals) = serde_json::from_str::<LegacyUsageTotals>(&text)
    {
        let res = db.write(|uow| {
            uow.execute(
                "INSERT OR REPLACE INTO ai_usage_totals (id, day_key, today_tokens, month_key, month_tokens, updated_at_ms)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    totals.day_key,
                    totals.today_tokens as i64,
                    totals.month_key,
                    totals.month_tokens as i64,
                    uow.now_ms(),
                ],
            )
            .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))?;
            Ok(())
        });
        if res.is_ok() {
            mark_migrated(&usage_path);
        }
    }

    let checkpoints_dir = ai_root.join("checkpoints");
    if let Ok(entries) = fs::read_dir(&checkpoints_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path)
                && let Ok(manifest) = serde_json::from_str::<CheckpointManifest>(&text)
                && ai_store.save_checkpoint_manifest(&manifest).is_ok()
            {
                mark_migrated(&path);
            }
        }
    }

    let sessions_dir = ai_root.join("sessions");
    if let Ok(entries) = fs::read_dir(&sessions_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(conv_id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(text) = fs::read_to_string(&path)
                && let Ok(tree) = SessionTree::from_jsonl_with_active_leaf(&text, None)
            {
                let items: Vec<_> = tree.all_entries().into_iter().cloned().collect();
                if ai_store.append_session_entries(conv_id, &items).is_ok() {
                    mark_migrated(&path);
                }
            }
        }
    }
}
