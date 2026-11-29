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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SettingsDomain {
    Appearance,
    Terminal,
    Sync,
    LocalDevice,
}

impl SettingsDomain {
    const ALL: [Self; 4] = [Self::Appearance, Self::Terminal, Self::Sync, Self::LocalDevice];

    const fn key(self) -> &'static str {
        match self {
            Self::Appearance => DOMAIN_APPEARANCE,
            Self::Terminal => DOMAIN_TERMINAL,
            Self::Sync => DOMAIN_SYNC,
            Self::LocalDevice => LOCAL_DEVICE,
        }
    }

    const fn is_syncable(self) -> bool {
        !matches!(self, Self::LocalDevice)
    }
}

/// 显式映射 `AppSettings` 顶层字段到所属配置域。
///
/// 禁止使用 `_` 静默兜底：新增字段若未显式声明归属，保存时将直接失败并由单元测试拦截，
/// 防止本机专属设置（如路径、窗口尺寸）意外泄漏到跨设备同步流。
fn domain_for_field(field: &str) -> Result<SettingsDomain, AppError> {
    match field {
        "performance"
        | "local_shell"
        | "local_shell_args"
        | "local_terminal_run_as_admin"
        | "window"
        | "logs"
        | "zmodem"
        | "audit"
        | "monitor" => Ok(SettingsDomain::LocalDevice),
        "language" | "appearance" | "activity_bar" | "status_bar" | "block_view" => {
            Ok(SettingsDomain::Appearance)
        }
        "terminal_interaction" | "terminal_profile" | "shortcuts" | "snippets" | "triggers" => {
            Ok(SettingsDomain::Terminal)
        }
        "sftp"
        | "sync"
        | "history"
        | "proxy"
        | "allow_sha1_publickey_auth"
        | "container_registries"
        | "container_automation"
        | "git" => Ok(SettingsDomain::Sync),
        _ => Err(AppError::with_detail(
            ErrorCode::Configuration,
            format!("AppSettings 字段 `{field}` 未声明同步域归属"),
        )),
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

        let mut buckets: BTreeMap<SettingsDomain, Map<String, Value>> = BTreeMap::new();
        for domain in SettingsDomain::ALL {
            buckets.insert(domain, Map::new());
        }
        for (field, value) in root_map {
            let domain = domain_for_field(&field)?;
            if let Some(bucket) = buckets.get_mut(&domain) {
                bucket.insert(field, value);
            }
        }

        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            let mut select_stmt = uow
                .prepare_cached("SELECT value_json FROM app_settings WHERE key = ?1")
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut upsert_stmt = uow
                .prepare_cached(
                    "INSERT INTO app_settings (key, value_json, revision, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(key) DO UPDATE SET
                       value_json = excluded.value_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;

            for (domain, map) in buckets {
                let domain_key = domain.key();
                let syncable = domain.is_syncable();
                let json = serde_json::to_string(&Value::Object(map))
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                let existing: Option<String> = select_stmt
                    .query_row([domain_key], |row| row.get(0))
                    .optional()
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                if existing.as_deref() == Some(json.as_str()) {
                    continue;
                }
                let rev = if syncable { uow.next_revision()? } else { 0 };
                upsert_stmt
                    .execute(params![domain_key, json, rev, now_ms])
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

    #[test]
    fn all_app_settings_fields_have_explicit_domain() {
        let value = serde_json::to_value(AppSettings::default()).expect("序列化默认设置失败");
        let obj = value.as_object().expect("AppSettings 应为 JSON 对象");
        for field in obj.keys() {
            super::domain_for_field(field)
                .unwrap_or_else(|err| panic!("字段 `{field}` 未配置同步域归属: {err}"));
        }
    }
}
