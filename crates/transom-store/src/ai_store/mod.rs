//! AI 助手本地持久化：供应商配置、树状 JSONL 会话、三层记忆与审计日志路径。
//!
//! 设计原理（Why）：
//! - 配置文件 `ai/config.json` 仅保存供应商端点与模型能力，API Key 统一走 [`SecretStore`] 钥匙串；
//! - 会话采用轻量 `index.json` + 追加写 `sessions/<id>.jsonl`，兼顾侧栏秒开与追加低 IO；
//! - 所有动态文件名均经过 `resolve_sandbox_path` 规范化校验，杜绝路径穿越。

mod audit;
mod branch;
mod checkpoint;
mod goal;
mod journal;
mod knowledge;
mod memory_usage;
mod resource_scope;
mod session;
mod view_state;

pub use branch::BranchPage;
pub use knowledge::{KnowledgeDoc, KnowledgeFingerprint};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::{AiError, AiSettings, ConversationSummary, SkillDefinition};
use transom_core::{AppError, SecretKey, SecretStore};
use zeroize::Zeroizing;

use crate::db::{ChangeOp, DbHandle, map_sql_err};

/// AI 配置文件允许读取的最大字节数。
const MAX_AI_CONFIG_BYTES: u64 = 1024 * 1024;

type CachedIndex = (Arc<Vec<ConversationSummary>>, usize);
type CachedSkills = (Option<SystemTime>, Vec<SkillDefinition>);

/// AI 助手本地数据仓储（结构化配置、会话与审计入 SQLite，记忆/技能/检查点正文保留资产目录）。
#[derive(Clone)]
pub struct AiStore {
    pub(super) root: PathBuf,
    pub(super) db: DbHandle,
    pub(super) index_lock: Arc<Mutex<()>>,
    pub(super) index_cache: Arc<Mutex<Option<CachedIndex>>>,
    pub(super) usage_lock: Arc<Mutex<()>>,
    pub(super) checkpoint_lock: Arc<Mutex<()>>,
    pub(super) skills_cache: Arc<Mutex<Option<CachedSkills>>>,
}

impl std::fmt::Debug for AiStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiStore").field("root", &self.root).finish()
    }
}

impl AiStore {
    /// 使用指定根目录构造独立存储实例（自动初始化 `ai.db`，供单元测试隔离使用）。
    pub fn with_root(root: PathBuf) -> Self {
        let db = match DbHandle::open(root.join("ai.db")) {
            Ok(db) => db,
            Err(err) => DbHandle::broken(err.to_string()),
        };
        Self::with_root_and_db(root, db)
    }

    /// 使用指定根目录与共享数据库句柄构造存储实例（由 `StorageService` 统一装配）。
    pub fn with_root_and_db(root: PathBuf, db: DbHandle) -> Self {
        Self {
            root,
            db,
            index_lock: Arc::new(Mutex::new(())),
            index_cache: Arc::new(Mutex::new(None)),
            usage_lock: Arc::new(Mutex::new(())),
            checkpoint_lock: Arc::new(Mutex::new(())),
            skills_cache: Arc::new(Mutex::new(None)),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// 读取 AI 配置（不存在时返回默认值）。
    pub fn load_settings(&self) -> Result<AiSettings, AiError> {
        let raw: Option<String> = self
            .db
            .read(|conn| {
                conn.query_row(
                    "SELECT data_json FROM ai_settings WHERE id = 'default'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| map_sql_err("读取 AI 配置", err))
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_settings".to_owned(),
                reason: err.to_string(),
            })?;
        match raw {
            Some(text) => serde_json::from_str(&text).map_err(|err| AiError::StorageFailed {
                target: "ai_settings".to_owned(),
                reason: err.to_string(),
            }),
            None => {
                let legacy_path = self.root.join("config.json");
                if legacy_path.is_file() {
                    let text =
                        fs::read_to_string(&legacy_path).map_err(|err| AiError::StorageFailed {
                            target: legacy_path.display().to_string(),
                            reason: err.to_string(),
                        })?;
                    return serde_json::from_str(&text).map_err(|err| AiError::StorageFailed {
                        target: legacy_path.display().to_string(),
                        reason: err.to_string(),
                    });
                }
                Ok(AiSettings::default())
            }
        }
    }

    /// 原子写入 AI 配置（不含明文 API Key），并登记同步 `change_log`。
    pub fn save_settings(&self, settings: &AiSettings) -> Result<(), AiError> {
        let payload = serde_json::to_string(settings).map_err(|err| AiError::StorageFailed {
            target: "ai_settings".to_owned(),
            reason: err.to_string(),
        })?;
        if payload.len() as u64 > MAX_AI_CONFIG_BYTES {
            return Err(AiError::StorageFailed {
                target: "ai_settings".to_owned(),
                reason: format!(
                    "AI 配置超过体积上限（实际 {} 字节，上限 {MAX_AI_CONFIG_BYTES} 字节）",
                    payload.len()
                ),
            });
        }
        self.db
            .write(|uow| {
                let rev = uow.next_revision()?;
                uow.execute(
                    "INSERT INTO ai_settings (id, data_json, revision, updated_at_ms)
                     VALUES ('default', ?1, ?2, ?3)
                     ON CONFLICT(id) DO UPDATE SET
                       data_json = excluded.data_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms",
                    params![payload, rev, uow.now_ms()],
                )
                .map_err(|err| map_sql_err("写入 AI 配置", err))?;
                uow.record_change("ai_settings", "default", ChangeOp::Upsert, rev, &payload)
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_settings".to_owned(),
                reason: err.to_string(),
            })
    }

    /// 从 OS Keyring 读取指定供应商的 API Key。
    pub fn load_provider_api_key(
        &self,
        secrets: &dyn SecretStore,
        provider_id: &str,
    ) -> Result<Option<Zeroizing<String>>, AppError> {
        secrets.get(&SecretKey::ai_provider_key(provider_id))
    }

    /// 将指定供应商的 API Key 写入 OS Keyring。
    pub fn save_provider_api_key(
        &self,
        secrets: &dyn SecretStore,
        provider_id: &str,
        api_key: &str,
    ) -> Result<(), AppError> {
        let key = SecretKey::ai_provider_key(provider_id);
        if api_key.trim().is_empty() {
            secrets.delete(&key)
        } else {
            secrets.set(&key, api_key.trim())
        }
    }
}

/// 单个文件名允许的最大字节数，为常见文件系统的 255 字节限制预留空间。
const MAX_FILE_NAME_BYTES: usize = 240;

/// 将外部标识编码为可逆、无碰撞的文件名。
///
/// 旧实现把每类非法字符都替换为 `_`，会让不同标识映射到同一路径并互相
/// 覆盖。百分号编码只保留 ASCII 字母、数字、`-` 和 `_`，其余 UTF-8 字节
/// 原样编码，因此既不可能产生路径分隔符，也不会丢失原始身份信息。代价是
/// 非 ASCII 标识的文件名会变长，超限时明确拒绝而不是冒险截断。
pub(super) fn encode_id_filename(raw_id: &str, ext: &str) -> Result<String, AiError> {
    let stem = if raw_id.is_empty() { "default" } else { raw_id };
    let mut encoded =
        String::with_capacity(stem.len().saturating_mul(3).saturating_add(ext.len() + 1));
    for byte in stem.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(&mut encoded, "%{byte:02X}").map_err(|err| AiError::StorageFailed {
                target: raw_id.to_owned(),
                reason: format!("编码 AI 文件名失败: {err}"),
            })?;
        }
    }
    encoded.push('.');
    encoded.push_str(ext);
    if encoded.len() > MAX_FILE_NAME_BYTES {
        return Err(AiError::StorageFailed {
            target: raw_id.to_owned(),
            reason: format!(
                "AI 文件名编码后超过体积上限（实际 {} 字节，上限 {MAX_FILE_NAME_BYTES} 字节）",
                encoded.len()
            ),
        });
    }
    Ok(encoded)
}

/// 解析动态标识对应的沙箱文件，并迁移旧版下划线替换命名。
///
/// 新文件名保持旧版安全标识不变，因此绝大多数存量文件无需迁移；仅当旧版
/// 文件名与新名称不同且旧文件存在时，才原子重命名一次。若两个旧标识曾映射
/// 到同一文件，数据本身已无法区分，只能保留先访问到的会话。
pub(super) fn resolve_id_file_path(
    root: &Path,
    raw_id: &str,
    ext: &str,
) -> Result<PathBuf, AiError> {
    let encoded = encode_id_filename(raw_id, ext)?;
    let path = transom_ai_contracts::resolve_sandbox_path(root, Path::new(&encoded))?;
    if path.exists() {
        return Ok(path);
    }

    let legacy_stem: String = if raw_id.is_empty() {
        "default".to_owned()
    } else {
        raw_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect()
    };
    let legacy_name = format!("{legacy_stem}.{ext}");
    let legacy_path = transom_ai_contracts::resolve_sandbox_path(root, Path::new(&legacy_name))?;
    if legacy_path != path && legacy_path.exists() {
        fs::rename(&legacy_path, &path).map_err(|err| AiError::StorageFailed {
            target: path.display().to_string(),
            reason: format!("迁移旧版 AI 文件失败: {err}"),
        })?;
    }
    Ok(path)
}

#[cfg(test)]
mod filename_tests {
    use super::{encode_id_filename, resolve_id_file_path};

    #[test]
    fn encoded_ids_are_reversible_and_collision_free() {
        let slash = encode_id_filename("a/b", "jsonl").expect("编码斜杠标识失败");
        let question = encode_id_filename("a?b", "jsonl").expect("编码问号标识失败");
        let literal_escape = encode_id_filename("a%2Fb", "jsonl").expect("编码百分号标识失败");
        let traversal = encode_id_filename("../../escape", "jsonl").expect("编码越权标识失败");

        assert_ne!(slash, question);
        assert_ne!(slash, literal_escape);
        assert!(!traversal.contains('/'));
        assert!(!traversal.contains('\\'));
    }

    #[test]
    fn legacy_encoded_file_is_migrated_without_losing_content() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let legacy = dir.path().join("a_b.jsonl");
        std::fs::write(&legacy, "legacy").expect("写入旧文件失败");

        let migrated = resolve_id_file_path(dir.path(), "a/b", "jsonl").expect("迁移旧文件失败");

        assert!(!legacy.exists());
        assert_eq!(
            std::fs::read_to_string(migrated).expect("读取迁移文件失败"),
            "legacy"
        );
    }
}

#[cfg(test)]
mod settings_tests {
    use super::{AiStore, MAX_AI_CONFIG_BYTES};

    #[test]
    fn missing_config_uses_defaults() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        assert_eq!(
            store
                .load_settings()
                .expect("缺失配置应返回默认值")
                .providers
                .len(),
            0
        );
    }

    #[test]
    fn rejects_oversized_config_before_saving() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let mut settings = transom_ai_contracts::AiSettings::default();
        settings
            .disabled_skills
            .push("x".repeat(usize::try_from(MAX_AI_CONFIG_BYTES + 1).expect("上限可转换")));

        let error = store
            .save_settings(&settings)
            .expect_err("超限配置必须失败");
        assert!(error.to_string().contains("体积上限"));
    }
}
