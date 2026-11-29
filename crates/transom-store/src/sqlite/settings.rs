//! 基于 SQLite 的分域应用设置仓储实现。
//!
//! 设计原理（Why）：
//! - 将 `AppSettings` 拆分为 3 个跨设备同步域（`domain:appearance`、`domain:terminal`、
//!   `domain:sync`）与 1 个本机专属域（`local:device`）分别存行；
//! - 调整窗口尺寸、性能 HUD 或日志级别等本机状态只更新 `local:device`，不触发 `change_log`，
//!   避免把本机屏幕尺寸或本地 Shell 路径同步到另一台机器；
//! - 对外仍完整实现 `SettingsStore` 契约，上层无需感知分域细节。

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value};
use transom_core::{AppError, AppSettings, ErrorCode, SettingsStore};

use crate::db::{ChangeOp, DbHandle};

const LEGACY_SETTINGS_ROW_KEY: &str = "app_settings";
const DOMAIN_APPEARANCE: &str = "domain:appearance";
const DOMAIN_TERMINAL: &str = "domain:terminal";
const DOMAIN_SYNC: &str = "domain:sync";
const LOCAL_DEVICE: &str = "local:device";

const ALL_DOMAIN_KEYS: &[&str] = &[
    DOMAIN_APPEARANCE,
    DOMAIN_TERMINAL,
    DOMAIN_SYNC,
    LOCAL_DEVICE,
];

fn domain_for_field(field: &str) -> (&'static str, bool) {
    match field {
        "performance"
        | "local_shell"
        | "local_shell_args"
        | "local_terminal_run_as_admin"
        | "window"
        | "logs" => (LOCAL_DEVICE, false),
        "language" | "appearance" | "activity_bar" | "status_bar" => (DOMAIN_APPEARANCE, true),
        "terminal_interaction" | "terminal_profile" | "shortcuts" | "snippets" | "triggers" => {
            (DOMAIN_TERMINAL, true)
        }
        _ => (DOMAIN_SYNC, true),
    }
}

/// SQLite 实现的分域应用设置仓储。
pub struct SqliteSettingsStore {
    db: DbHandle,
}

impl SqliteSettingsStore {
    /// 使用共享数据库句柄构造设置仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl SettingsStore for SqliteSettingsStore {
    fn load(&self) -> Result<AppSettings, AppError> {
        self.db.read(|conn| {
            let mut merged = Map::new();
            let mut found_domain = false;
            {
                let mut stmt = conn
                    .prepare(
                        "SELECT key, value_json FROM app_settings
                         WHERE key IN ('domain:appearance', 'domain:terminal', 'domain:sync', 'local:device')",
                    )
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for item in rows {
                    let (_key, raw) =
                        item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    found_domain = true;
                    let part: Value = serde_json::from_str(&raw)
                        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                    if let Value::Object(obj) = part {
                        for (k, v) in obj {
                            merged.insert(k, v);
                        }
                    }
                }
            }

            if found_domain {
                return serde_json::from_value(Value::Object(merged))
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()));
            }

            // 兼容旧版单行整包存储（key = 'app_settings'）。
            let legacy_raw: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM app_settings WHERE key = ?1",
                    [LEGACY_SETTINGS_ROW_KEY],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            match legacy_raw {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string())),
                None => Ok(AppSettings::default()),
            }
        })
    }

    fn save(&self, settings: &AppSettings) -> Result<(), AppError> {
        let Value::Object(root_map) = serde_json::to_value(settings)
            .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?
        else {
            return Err(AppError::with_detail(
                ErrorCode::Configuration,
                "AppSettings 序列化结果不是 JSON 对象".to_owned(),
            ));
        };

        let mut buckets: BTreeMap<&'static str, (bool, Map<String, Value>)> = BTreeMap::new();
        for &key in ALL_DOMAIN_KEYS {
            buckets.insert(key, (key != LOCAL_DEVICE, Map::new()));
        }
        for (field, value) in root_map {
            let (domain, syncable) = domain_for_field(&field);
            if let Some(bucket) = buckets.get_mut(domain) {
                bucket.0 = syncable;
                bucket.1.insert(field, value);
            }
        }

        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            for (domain_key, (syncable, map)) in buckets {
                let json = serde_json::to_string(&Value::Object(map))
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                let existing: Option<String> = uow
                    .query_row(
                        "SELECT value_json FROM app_settings WHERE key = ?1",
                        [domain_key],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                if existing.as_deref() == Some(json.as_str()) {
                    continue;
                }
                let rev = if syncable { uow.next_revision()? } else { 0 };
                uow.execute(
                    "INSERT INTO app_settings (key, value_json, revision, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(key) DO UPDATE SET
                       value_json = excluded.value_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms",
                    params![domain_key, json, rev, now_ms],
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                if syncable {
                    uow.record_change(
                        "app_settings_domain",
                        domain_key,
                        ChangeOp::Upsert,
                        rev,
                        &json,
                    )?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteSettingsStore;
    use crate::db::DbHandle;
    use transom_core::{AppSettings, SettingsStore};

    #[test]
    fn local_only_changes_do_not_emit_change_log() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteSettingsStore::new(db.clone());
        let mut settings = AppSettings::default();
        store.save(&settings).expect("首次保存设置失败");

        let count_after_init: i64 = db
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
                    .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
            })
            .expect("读取 change_log 失败");

        // 仅修改本机窗口尺寸与本地 Shell：不应产生任何新的同步 change_log。
        settings.window.window_width = 1440.0;
        settings.local_shell = Some("/bin/zsh".to_owned());
        store.save(&settings).expect("保存本机设置失败");
        let count_after_local: i64 = db
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
                    .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
            })
            .expect("读取 change_log 失败");
        assert_eq!(count_after_init, count_after_local);

        // 修改跨设备同步字段 language：应产生 1 条新 change_log。
        settings.language = "en-US".to_owned();
        store.save(&settings).expect("保存同步设置失败");
        let count_after_sync: i64 = db
            .read(|c| {
                c.query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
                    .map_err(|e| transom_core::AppError::with_detail(transom_core::ErrorCode::Io, e.to_string()))
            })
            .expect("读取 change_log 失败");
        assert_eq!(count_after_sync, count_after_local + 1);
        assert_eq!(store.load().expect("重读设置失败").window.window_width, 1440.0);
    }
}
