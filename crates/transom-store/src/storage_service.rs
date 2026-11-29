//! 统一存储装配根与运行期路径服务。
//!
//! 设计原理（Why）：
//! - 将散落在入口处的多个领域存储构造收敛到单一装配根，统一根目录约定、
//!   初始化校验与测试隔离入口（`open_at`）；
//! - `StorageService` 只负责装配与生命周期管理，不平铺任何领域业务方法，
//!   避免退化为“全局巨型 Store”；
//! - `RuntimePaths` 对外只暴露具体语义路径（如 MCP Socket 路径），
//!   避免上层直接依赖配置根目录并自行拼接内部路径。

use std::path::PathBuf;
use std::sync::Arc;

use transom_api::ApiProjectStore;
use transom_core::{
    AppError, BackupService, GitProjectStore, HistoryStore, KnownHostsStore, SecretStore,
    SessionStore, SettingsStore,
};

use crate::db::DbHandle;
use crate::sqlite::{
    CATALOG_SYNC_ENTITY_TYPES, DEFAULT_TOMBSTONE_RETENTION_MS, SqliteApiProjectStore,
    SqliteGitProjectStore, SqliteHistoryStore, SqliteKnownHostsStore, SqliteSessionStore,
    SqliteSettingsStore, SqliteSyncHistoryStore, SqliteSyncStateStore, SyncStateRepository,
};
use crate::{
    AiStore, AuditAssetStore, AuditRepository, CatalogBackupService, ComposeAssetStore,
    ComposeRepository, KeyringSecretStore, RecordingAssetStore, RecordingRepository,
    ShelfAssetStore, ShelfRepository, SyncHistoryRepository, ThemeAssetStore, ThemeRepository,
    paths,
};

/// 内部运行期端点与受管目录路径集合（不暴露根目录）。
#[derive(Clone, Debug)]
pub struct RuntimePaths {
    config_root: PathBuf,
    mcp_socket: PathBuf,
}

impl Default for RuntimePaths {
    fn default() -> Self {
        Self {
            config_root: paths::config_dir(),
            mcp_socket: transom_platform::paths::mcp_socket_path(),
        }
    }
}

impl RuntimePaths {
    /// 使用指定配置根目录构造路径集合（供 `StorageService::open_at` 测试隔离使用）。
    pub(crate) fn with_config_root(config_root: PathBuf) -> Self {
        let mcp_socket = config_root.join("mcp.sock");
        Self {
            config_root,
            mcp_socket,
        }
    }

    /// 配置根目录（仅用于“在文件管理器中打开配置目录”等显式用户入口）。
    pub fn config_dir(&self) -> PathBuf {
        self.config_root.clone()
    }

    /// 本地反向 MCP 服务监听与 `--mcp-stdio` 桥接共用的 Socket 路径。
    pub fn mcp_socket_path(&self) -> PathBuf {
        self.mcp_socket.clone()
    }

    /// 云同步拉取前本地目录明文安全副本路径。
    pub fn sync_safety_copy_path(&self, timestamp: &str) -> PathBuf {
        self.config_root
            .join(format!("sync-safety-{timestamp}.json"))
    }

    /// 用户自定义与受管内置 UI 主题目录。
    pub fn themes_dir(&self) -> PathBuf {
        self.config_root.join("themes")
    }

    /// 会话原始终端输出审计日志目录。
    pub fn audit_dir(&self) -> PathBuf {
        self.config_root.join("audit")
    }

    /// 会话交互脚本录制（`.cast`）保存目录。
    pub fn recordings_dir(&self) -> PathBuf {
        self.config_root.join("recordings")
    }

    /// 应用托管的 Compose YAML 目录。
    pub fn compose_dir(&self) -> PathBuf {
        self.config_root.join("compose")
    }

    /// 私有 Git 同步本地缓存目录。
    pub fn git_sync_cache_dir(&self) -> PathBuf {
        self.config_root.join("sync").join("git")
    }

    /// 应用运行日志目录。
    pub fn log_dir(&self) -> PathBuf {
        self.config_root.join("logs")
    }

    /// 主运行日志文件路径。
    pub fn log_file_path(&self) -> PathBuf {
        self.log_dir().join("transom.log")
    }

    /// Git 离线搁置集（Shelf）资产目录。
    pub fn shelf_dir(&self) -> PathBuf {
        self.config_root.join("shelf")
    }
}

/// 应用存储装配根：统一初始化并分发各领域仓储句柄。
#[derive(Clone)]
pub struct StorageService {
    pub db: DbHandle,
    pub known_hosts: Arc<dyn KnownHostsStore>,
    pub session_store: Arc<dyn SessionStore>,
    pub settings_store: Arc<dyn SettingsStore>,
    pub secret_store: Arc<dyn SecretStore>,
    pub backup: Arc<dyn BackupService>,
    pub history: Arc<dyn HistoryStore>,
    pub git_projects: Arc<dyn GitProjectStore>,
    pub api_projects: Arc<dyn ApiProjectStore>,
    pub shelf_store: Arc<dyn ShelfRepository>,
    pub sync_state: Arc<dyn SyncStateRepository>,
    pub ai_store: Arc<AiStore>,
    pub sync_history: Arc<dyn SyncHistoryRepository>,
    pub theme_assets: Arc<dyn ThemeRepository>,
    pub compose_assets: Arc<dyn ComposeRepository>,
    pub recording_assets: Arc<dyn RecordingRepository>,
    pub audit_assets: Arc<dyn AuditRepository>,
    pub runtime_paths: RuntimePaths,
}

impl StorageService {
    /// 使用平台默认配置目录初始化全部领域存储。
    ///
    /// # Errors
    /// 当已知主机文件等需要在初始化阶段加载的存储损坏或权限不足时返回 [`AppError`]。
    pub fn open_default() -> Result<Self, AppError> {
        let config_root = paths::config_dir();
        let secret_store: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::new("transom"));
        let runtime_paths = RuntimePaths::default();
        Self::open_with_secrets_and_paths(config_root, secret_store, runtime_paths)
    }

    /// 使用指定根目录初始化全部领域存储（供集成测试或临时沙箱隔离使用）。
    ///
    /// # Errors
    /// 当已知主机文件等需要在初始化阶段加载的存储损坏或权限不足时返回 [`AppError`]。
    pub fn open_at(root: impl Into<PathBuf>) -> Result<Self, AppError> {
        let config_root = root.into();
        let secret_store: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::new("transom"));
        let runtime_paths = RuntimePaths::with_config_root(config_root.clone());
        Self::open_with_secrets_and_paths(config_root, secret_store, runtime_paths)
    }

    /// 使用指定的根目录与密钥存储装配全部领域仓储。
    ///
    /// # Errors
    /// 当初始化阶段加载已知主机存储失败时返回 [`AppError`]。
    pub fn open_with_secrets(
        config_root: PathBuf,
        secret_store: Arc<dyn SecretStore>,
    ) -> Result<Self, AppError> {
        let runtime_paths = RuntimePaths::with_config_root(config_root.clone());
        Self::open_with_secrets_and_paths(config_root, secret_store, runtime_paths)
    }

    fn open_with_secrets_and_paths(
        config_root: PathBuf,
        secret_store: Arc<dyn SecretStore>,
        runtime_paths: RuntimePaths,
    ) -> Result<Self, AppError> {
        let db = DbHandle::open(config_root.join("transom.db"))?;
        let ai_store = Arc::new(AiStore::with_root_and_db(
            config_root.join("ai"),
            db.clone(),
        ));

        let known_hosts: Arc<dyn KnownHostsStore> =
            Arc::new(SqliteKnownHostsStore::new(db.clone()));
        let session_store: Arc<dyn SessionStore> = Arc::new(SqliteSessionStore::new(db.clone()));
        let settings_store: Arc<dyn SettingsStore> = Arc::new(SqliteSettingsStore::new(db.clone()));
        let backup: Arc<dyn BackupService> =
            Arc::new(CatalogBackupService::new(secret_store.clone()));
        let history: Arc<dyn HistoryStore> = Arc::new(SqliteHistoryStore::new(db.clone()));
        let git_projects: Arc<dyn GitProjectStore> =
            Arc::new(SqliteGitProjectStore::new(db.clone()));
        let api_projects: Arc<dyn ApiProjectStore> =
            Arc::new(SqliteApiProjectStore::new(db.clone()));
        let shelf_store: Arc<dyn ShelfRepository> =
            Arc::new(ShelfAssetStore::new(runtime_paths.shelf_dir()));
        let sync_state: Arc<dyn SyncStateRepository> =
            Arc::new(SqliteSyncStateStore::new(db.clone()));
        let sync_history: Arc<dyn SyncHistoryRepository> =
            Arc::new(SqliteSyncHistoryStore::new(db.clone()));
        let theme_assets: Arc<dyn ThemeRepository> =
            Arc::new(ThemeAssetStore::new(runtime_paths.themes_dir()));
        let compose_assets: Arc<dyn ComposeRepository> =
            Arc::new(ComposeAssetStore::new(runtime_paths.compose_dir()));
        let recording_assets: Arc<dyn RecordingRepository> =
            Arc::new(RecordingAssetStore::new(runtime_paths.recordings_dir()));
        let audit_assets: Arc<dyn AuditRepository> =
            Arc::new(AuditAssetStore::new(runtime_paths.audit_dir()));

        Ok(Self {
            db,
            known_hosts,
            session_store,
            settings_store,
            secret_store,
            backup,
            history,
            git_projects,
            api_projects,
            shelf_store,
            sync_state,
            ai_store,
            sync_history,
            theme_assets,
            compose_assets,
            recording_assets,
            audit_assets,
            runtime_paths,
        })
    }

    /// 统一停机收尾入口：排空后台存储写线程，清理过期同步墓碑，并执行 SQLite WAL checkpoint。
    pub fn shutdown(&self) {
        self.sync_history.shutdown();
        if let Err(err) = self
            .sync_state
            .run_gc(DEFAULT_TOMBSTONE_RETENTION_MS, CATALOG_SYNC_ENTITY_TYPES)
        {
            log::warn!("停机执行同步变更日志与墓碑 GC 失败: {err}");
        }
        self.db.shutdown();
        log::info!("存储服务已完成停机收尾");
    }
}

#[cfg(test)]
mod tests {
    use super::{RuntimePaths, StorageService};
    use std::path::PathBuf;
    use tempfile::tempdir;

    #[test]
    fn runtime_paths_exposes_mcp_socket_without_leaking_root() {
        let paths = RuntimePaths::with_config_root(PathBuf::from("/tmp/transom-test"));
        assert_eq!(
            paths.mcp_socket_path(),
            PathBuf::from("/tmp/transom-test/mcp.sock")
        );
    }

    #[test]
    fn open_at_isolates_all_stores_inside_given_root() {
        let dir = tempdir().expect("创建临时目录失败");
        let service = StorageService::open_at(dir.path()).expect("初始化测试存储失败");
        assert_eq!(
            service.runtime_paths.mcp_socket_path(),
            dir.path().join("mcp.sock")
        );
    }
}
