//! AI 配置的唯一事实源、串行保存与运行快照。
//!
//! 设计原理（Why）：
//! - UI 编辑副本、磁盘文件和运行期全局状态曾经是三份来源，保存尚未完成时启动运行会读到旧配置；
//! - 控制平面持有唯一内存快照，保存命令先串行落盘、成功后替换快照，再向 UI 发送确认；
//! - 加载失败时显式保留告警并使用默认配置，运行期不再反复读取磁盘或猜测配置状态。

use std::sync::Arc;

use parking_lot::RwLock;
use tokio::sync::Mutex;
use transom_ai::{AiError, AiSettings, DEFAULT_MAX_TURNS};
use transom_core::{AiProviderCredentialMutation, SecretStore};
use transom_store::AiStore;
use zeroize::Zeroizing;

/// 配置服务对外提供的只读快照。
pub(in crate::controller) struct AiConfigSnapshot {
    /// 与当前版本对应的序列化配置。
    pub(in crate::controller) settings_json: String,
    /// 成功保存后单调递增的版本号。
    pub(in crate::controller) revision: u64,
    /// 启动加载失败时保留的告警；成功保存后清空。
    pub(in crate::controller) load_error: Option<String>,
}

#[derive(Clone)]
struct AiConfigState {
    settings: AiSettings,
    revision: u64,
    load_error: Option<String>,
}

/// 控制平面 AI 配置服务。
pub(in crate::controller) struct AiConfigService {
    store: Arc<AiStore>,
    state: RwLock<AiConfigState>,
    write_lock: Mutex<()>,
}

impl AiConfigService {
    /// 从磁盘加载配置并建立进程内快照。
    ///
    /// 读取失败不会阻止应用启动，而是保留告警并回退到默认配置；调用方可通过
    /// [`Self::snapshot_json`] 将告警与默认快照一起下发给 UI。
    pub(in crate::controller) async fn load(store: Arc<AiStore>) -> Self {
        let load_store = store.clone();
        let (settings, load_error) =
            match tokio::task::spawn_blocking(move || load_store.load_settings()).await {
                Ok(Ok(mut settings)) => {
                    migrate_legacy_settings(&mut settings);
                    match settings.validate() {
                        Ok(()) => (settings, None),
                        Err(error) => {
                            log::warn!("AI 配置校验失败，使用默认配置继续运行: {error}");
                            (AiSettings::default(), Some(error.to_string()))
                        }
                    }
                }
                Ok(Err(err)) => {
                    log::warn!("加载 AI 配置失败，使用默认配置继续运行: {err}");
                    (AiSettings::default(), Some(err.to_string()))
                }
                Err(err) => {
                    log::warn!("AI 配置加载任务异常结束，使用默认配置继续运行: {err}");
                    (
                        AiSettings::default(),
                        Some(format!("AI 配置加载任务异常结束: {err}")),
                    )
                }
            };
        Self::from_parts(store, settings, load_error)
    }

    /// 使用指定配置建立服务，供测试或明确的降级路径使用。
    #[cfg(test)]
    pub(in crate::controller) fn new(store: Arc<AiStore>, settings: AiSettings) -> Self {
        Self::from_parts(store, settings, None)
    }

    fn from_parts(store: Arc<AiStore>, settings: AiSettings, load_error: Option<String>) -> Self {
        Self {
            store,
            state: RwLock::new(AiConfigState {
                settings,
                revision: 0,
                load_error,
            }),
            write_lock: Mutex::new(()),
        }
    }

    /// 获取当前配置快照。
    pub(in crate::controller) fn snapshot(&self) -> AiSettings {
        self.state.read().settings.clone()
    }

    /// 获取当前配置版本号。
    pub(in crate::controller) fn revision(&self) -> u64 {
        self.state.read().revision
    }

    /// 获取当前一致的版本化 JSON 快照。
    pub(in crate::controller) fn snapshot_json(&self) -> Result<AiConfigSnapshot, AiError> {
        let state = self.state.read();
        let settings_json =
            serde_json::to_string(&state.settings).map_err(|err| AiError::StorageFailed {
                target: "序列化 AI 设置".to_owned(),
                reason: err.to_string(),
            })?;
        Ok(AiConfigSnapshot {
            settings_json,
            revision: state.revision,
            load_error: state.load_error.clone(),
        })
    }

    /// 解析配置并可选地同时提交供应商凭据变更。
    ///
    /// # Errors
    /// JSON 解析、凭据读写、配置落盘或失败补偿回滚失败时返回 [`AiError`]。
    pub(in crate::controller) async fn replace_json_with_credential(
        &self,
        settings_json: &str,
        credential: Option<AiProviderCredentialMutation>,
        secret_store: Option<Arc<dyn SecretStore>>,
    ) -> Result<u64, AiError> {
        let settings: AiSettings =
            serde_json::from_str(settings_json).map_err(|err| AiError::StorageFailed {
                target: "解析 AI 设置".to_owned(),
                reason: err.to_string(),
            })?;
        self.replace_with_credential(settings, credential, secret_store)
            .await
    }

    /// 串行保存完整配置，成功后才替换运行期快照并递增版本。
    #[cfg(test)]
    pub(in crate::controller) async fn replace(
        &self,
        settings: AiSettings,
    ) -> Result<u64, AiError> {
        self.replace_with_credential(settings, None, None).await
    }

    /// 串行提交配置与可选凭据变更；配置失败时恢复旧凭据。
    ///
    /// # Errors
    /// 凭据读写失败、配置落盘失败或补偿回滚失败时返回 [`AiError`]。
    pub(in crate::controller) async fn replace_with_credential(
        &self,
        settings: AiSettings,
        credential: Option<AiProviderCredentialMutation>,
        secret_store: Option<Arc<dyn SecretStore>>,
    ) -> Result<u64, AiError> {
        settings.validate()?;
        if let Some(credential) = &credential {
            validate_credential_ownership(&settings, credential)?;
        }
        let _guard = self.write_lock.lock().await;
        let store = self.store.clone();
        let rollback = match (credential, secret_store) {
            (Some(credential), Some(secret_store)) => {
                Some(apply_credential_mutation(store.clone(), secret_store, credential).await?)
            }
            (Some(_), None) => {
                return Err(AiError::ConfigNotReady {
                    field: "凭据存储服务",
                });
            }
            (None, _) => None,
        };
        let persisted = settings.clone();
        let persist_result = tokio::task::spawn_blocking(move || store.save_settings(&persisted))
            .await
            .map_err(|err| AiError::StorageFailed {
                target: "AI 配置保存任务".to_owned(),
                reason: err.to_string(),
            })
            .and_then(|result| result);
        if let Err(persist_error) = persist_result {
            if let Some(rollback) = rollback
                && let Err(rollback_error) = rollback.credential.apply().await
            {
                return Err(AiError::StorageFailed {
                    target: "AI 配置与凭据事务补偿".to_owned(),
                    reason: format!(
                        "配置保存失败: {persist_error}；旧凭据恢复失败: {rollback_error}"
                    ),
                });
            }
            return Err(persist_error);
        }
        let mut state = self.state.write();
        let revision = state.revision.saturating_add(1);
        *state = AiConfigState {
            settings,
            revision,
            load_error: None,
        };
        Ok(revision)
    }
}

/// 将旧版本的低轮次硬上限提升为内部应急值。
///
/// 轮次上限不再作为用户日常调参入口，因此加载旧配置时统一提高，避免历史值
/// 继续导致长任务被过早暂停；真正失控的循环仍由内部上限和取消操作兜底。
fn migrate_legacy_settings(settings: &mut AiSettings) {
    // 15 是旧版本的默认低上限；其他值可能来自用户显式配置或损坏数据，交由校验处理。
    if settings.max_turns == 15 {
        let previous = settings.max_turns;
        settings.max_turns = DEFAULT_MAX_TURNS;
        log::info!("AI 配置的单次运行轮次上限已从 {previous} 提升到内部应急值 {DEFAULT_MAX_TURNS}");
    }
}

struct AppliedCredential {
    store: Arc<AiStore>,
    secret_store: Arc<dyn SecretStore>,
    provider_id: String,
    previous: Option<Zeroizing<String>>,
}

impl AppliedCredential {
    async fn apply(self) -> Result<(), AiError> {
        let Self {
            store,
            secret_store,
            provider_id,
            previous,
        } = self;
        let provider_for_task = provider_id.clone();
        tokio::task::spawn_blocking(move || match previous {
            Some(secret) => store.save_provider_api_key(
                secret_store.as_ref(),
                &provider_for_task,
                secret.as_str(),
            ),
            None => store.save_provider_api_key(secret_store.as_ref(), &provider_for_task, ""),
        })
        .await
        .map_err(|err| AiError::StorageFailed {
            target: "恢复 AI 供应商凭据任务".to_owned(),
            reason: err.to_string(),
        })?
        .map_err(|err| AiError::StorageFailed {
            target: format!("恢复 AI 供应商凭据（{provider_id}）"),
            reason: err.to_string(),
        })
    }
}

async fn apply_credential_mutation(
    store: Arc<AiStore>,
    secret_store: Arc<dyn SecretStore>,
    mutation: AiProviderCredentialMutation,
) -> Result<CredentialRollback, AiError> {
    let (provider_id, api_key) = match mutation {
        AiProviderCredentialMutation::Save {
            provider_id,
            api_key,
        } => (provider_id, Some(api_key)),
        AiProviderCredentialMutation::Delete { provider_id } => (provider_id, None),
    };
    let provider_id = provider_id.trim().to_owned();
    if provider_id.is_empty() {
        return Err(AiError::ConfigNotReady {
            field: "供应商 ID"
        });
    }

    let store_for_task = store.clone();
    let secrets_for_task = secret_store.clone();
    let provider_for_task = provider_id.clone();
    let previous = tokio::task::spawn_blocking(move || {
        store_for_task.load_provider_api_key(secrets_for_task.as_ref(), &provider_for_task)
    })
    .await
    .map_err(|err| AiError::StorageFailed {
        target: "读取旧 AI 供应商凭据任务".to_owned(),
        reason: err.to_string(),
    })?
    .map_err(|err| AiError::StorageFailed {
        target: format!("读取旧 AI 供应商凭据（{provider_id}）"),
        reason: err.to_string(),
    })?;

    let store_for_write = store.clone();
    let secrets_for_write = secret_store.clone();
    let provider_for_write = provider_id.clone();
    tokio::task::spawn_blocking(move || {
        store_for_write.save_provider_api_key(
            secrets_for_write.as_ref(),
            &provider_for_write,
            api_key.as_ref().map(|value| value.as_str()).unwrap_or(""),
        )
    })
    .await
    .map_err(|err| AiError::StorageFailed {
        target: "写入 AI 供应商凭据任务".to_owned(),
        reason: err.to_string(),
    })?
    .map_err(|err| AiError::StorageFailed {
        target: format!("写入 AI 供应商凭据（{provider_id}）"),
        reason: err.to_string(),
    })?;

    Ok(CredentialRollback {
        credential: AppliedCredential {
            store,
            secret_store,
            provider_id,
            previous,
        },
    })
}

struct CredentialRollback {
    credential: AppliedCredential,
}

fn validate_credential_ownership(
    settings: &AiSettings,
    mutation: &AiProviderCredentialMutation,
) -> Result<(), AiError> {
    match mutation {
        AiProviderCredentialMutation::Save { provider_id, .. }
            if !settings
                .providers
                .iter()
                .any(|provider| provider.id == *provider_id) =>
        {
            Err(AiError::StorageFailed {
                target: "AI 供应商凭据事务".to_owned(),
                reason: format!("配置中不存在供应商标识 `{provider_id}`，拒绝写入无归属密钥"),
            })
        }
        AiProviderCredentialMutation::Delete { provider_id }
            if settings
                .providers
                .iter()
                .any(|provider| provider.id == *provider_id) =>
        {
            Err(AiError::StorageFailed {
                target: "AI 供应商凭据事务".to_owned(),
                reason: format!("配置仍引用供应商标识 `{provider_id}`，拒绝提前删除密钥"),
            })
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use parking_lot::Mutex;
    use transom_ai::{AiError, AiSettings, DEFAULT_MAX_TURNS, ModelConfig, ProviderConfig};
    use transom_core::{AiProviderCredentialMutation, AppError, SecretKey, SecretStore};
    use transom_store::AiStore;
    use zeroize::Zeroizing;

    use super::AiConfigService;

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<HashMap<String, String>>,
    }

    impl SecretStore for MemorySecretStore {
        fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>, AppError> {
            Ok(self
                .values
                .lock()
                .get(&key.account())
                .cloned()
                .map(Zeroizing::new))
        }

        fn set(&self, key: &SecretKey, secret: &str) -> Result<(), AppError> {
            self.values.lock().insert(key.account(), secret.to_owned());
            Ok(())
        }

        fn delete(&self, key: &SecretKey) -> Result<(), AppError> {
            self.values.lock().remove(&key.account());
            Ok(())
        }
    }

    fn settings_with_model(model_id: &str) -> AiSettings {
        AiSettings {
            providers: vec![ProviderConfig {
                id: "provider-1".to_owned(),
                name: "测试供应商".to_owned(),
                models: vec![ModelConfig {
                    id: model_id.to_owned(),
                    name: model_id.to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            default_model: model_id.to_owned(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn replace_updates_snapshot_only_after_successful_persist() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = Arc::new(AiStore::with_root(dir.path().join("ai")));
        let service = AiConfigService::new(store.clone(), AiSettings::default());
        let next = settings_with_model("model-1");

        let revision = service.replace(next.clone()).await.expect("保存配置失败");
        assert_eq!(revision, 1);
        assert_eq!(service.snapshot().default_model, "model-1");
        assert_eq!(service.snapshot_json().expect("读取快照失败").revision, 1);
        assert_eq!(
            store.load_settings().expect("读取配置失败").default_model,
            "model-1"
        );
    }

    #[tokio::test]
    async fn failed_replace_keeps_snapshot_and_revision_unchanged() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let bad_root = dir.path().join("not-a-directory");
        std::fs::write(&bad_root, "file").expect("创建测试文件失败");
        let broken = AiConfigService::new(
            Arc::new(AiStore::with_root(bad_root)),
            AiSettings::default(),
        );
        let next = settings_with_model("must-not-apply");

        assert!(broken.replace(next).await.is_err());
        let snapshot = broken.snapshot_json().expect("读取失败快照失败");
        assert!(snapshot.settings_json.contains("\"default_model\":\"\""));
        assert_eq!(snapshot.revision, 0);
    }

    #[tokio::test]
    async fn load_failure_exposes_default_snapshot_and_warning() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let root = dir.path().join("ai");
        std::fs::create_dir_all(&root).expect("创建 AI 目录失败");
        std::fs::write(root.join("config.json"), "{invalid").expect("写入损坏配置失败");
        let service = AiConfigService::load(Arc::new(AiStore::with_root(root))).await;

        let snapshot = service.snapshot_json().expect("读取失败快照失败");
        assert_eq!(snapshot.revision, 0);
        assert!(snapshot.load_error.is_some());
        assert!(snapshot.settings_json.contains("\"default_model\":\"\""));
    }

    #[tokio::test]
    async fn legacy_low_turn_limit_is_migrated_to_internal_emergency_value() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = Arc::new(AiStore::with_root(dir.path().join("ai")));
        let settings = AiSettings {
            max_turns: 15,
            ..AiSettings::default()
        };
        store.save_settings(&settings).expect("保存旧配置失败");

        let service = AiConfigService::load(store).await;

        assert_eq!(service.snapshot().max_turns, DEFAULT_MAX_TURNS);
    }

    #[tokio::test]
    async fn concurrent_saves_keep_snapshot_consistent_with_disk() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = Arc::new(AiStore::with_root(dir.path().join("ai")));
        let service = AiConfigService::new(store.clone(), AiSettings::default());
        let first = settings_with_model("model-a");
        let second = settings_with_model("model-b");

        let (first_result, second_result) =
            tokio::join!(service.replace(first), service.replace(second));
        first_result.expect("第一次并发保存失败");
        second_result.expect("第二次并发保存失败");

        let snapshot = service.snapshot_json().expect("读取并发快照失败");
        let disk = store.load_settings().expect("读取并发配置失败");
        assert_eq!(snapshot.revision, 2);
        assert_eq!(
            snapshot.settings_json,
            serde_json::to_string(&disk).expect("序列化磁盘配置失败")
        );
    }

    #[tokio::test]
    async fn credential_and_settings_commit_together_and_delete_removes_key() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = Arc::new(AiStore::with_root(dir.path().join("ai")));
        let secrets = Arc::new(MemorySecretStore::default());
        let service = AiConfigService::new(store, AiSettings::default());
        let settings = settings_with_model("model-1");
        let settings_json = serde_json::to_string(&settings).expect("序列化设置失败");

        let deleted_settings = AiSettings::default();
        let deleted_settings_json =
            serde_json::to_string(&deleted_settings).expect("序列化删除后设置失败");
        service
            .replace_json_with_credential(
                &settings_json,
                Some(AiProviderCredentialMutation::Save {
                    provider_id: "provider-1".to_owned(),
                    api_key: Zeroizing::new("sk-new".to_owned()),
                }),
                Some(secrets.clone()),
            )
            .await
            .expect("配置与凭据事务应成功");
        assert_eq!(
            secrets
                .get(&SecretKey::ai_provider_key("provider-1"))
                .expect("读取密钥失败")
                .as_ref()
                .map(|secret| secret.as_str()),
            Some("sk-new")
        );

        service
            .replace_json_with_credential(
                &deleted_settings_json,
                Some(AiProviderCredentialMutation::Delete {
                    provider_id: "provider-1".to_owned(),
                }),
                Some(secrets.clone()),
            )
            .await
            .expect("删除凭据事务应成功");
        assert!(
            secrets
                .get(&SecretKey::ai_provider_key("provider-1"))
                .expect("读取密钥失败")
                .is_none()
        );
    }

    #[tokio::test]
    async fn failed_settings_save_restores_previous_credential() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let bad_root = dir.path().join("not-a-directory");
        std::fs::write(&bad_root, "file").expect("创建测试文件失败");
        let secrets = Arc::new(MemorySecretStore::default());
        secrets
            .set(&SecretKey::ai_provider_key("provider-1"), "sk-old")
            .expect("写入旧密钥失败");
        let service = AiConfigService::new(
            Arc::new(AiStore::with_root(bad_root)),
            AiSettings::default(),
        );
        let settings = settings_with_model("model-1");

        let error = service
            .replace_with_credential(
                settings,
                Some(AiProviderCredentialMutation::Save {
                    provider_id: "provider-1".to_owned(),
                    api_key: Zeroizing::new("sk-new".to_owned()),
                }),
                Some(secrets.clone()),
            )
            .await
            .expect_err("配置保存失败时必须返回错误");
        assert!(matches!(error, AiError::StorageFailed { .. }));
        assert_eq!(
            secrets
                .get(&SecretKey::ai_provider_key("provider-1"))
                .expect("读取密钥失败")
                .as_ref()
                .map(|secret| secret.as_str()),
            Some("sk-old")
        );
    }
}
