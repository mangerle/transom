use crate::backup::{
    BackupDocument, BackupExportOptions, BackupExportReport, BackupImportOptions, BackupSecret,
    SecretRestoreReport,
};
use crate::error::AppError;
use crate::ids::{FolderId, SessionId};
use crate::model::catalog::{SessionCatalog, SessionFolder};
use crate::model::git::GitRegistry;
use crate::model::session::Session;
use crate::model::settings::AppSettings;
use crate::secrets::SecretKey;
use std::path::Path;
use zeroize::Zeroizing;

/// 会话与文件夹的持久化读写契约。
///
/// 支持全量快照读写（用于冷启动加载与备份合并）以及单条增删的细粒度增量操作
/// （避免每次单条修改都全量序列化整个目录）。
pub trait SessionStore: Send + Sync {
    fn load(&self) -> Result<SessionCatalog, AppError>;
    fn save(&self, catalog: &SessionCatalog) -> Result<(), AppError>;

    /// 增量插入或更新单个会话（默认回退为全量读写，SQLite 实现为 O(1) 单行更新）。
    fn upsert_session(&self, session: &Session, _sort_order: usize) -> Result<(), AppError> {
        let mut catalog = self.load()?;
        if let Some(slot) = catalog.sessions.iter_mut().find(|s| s.id == session.id) {
            *slot = session.clone();
        } else {
            catalog.sessions.push(session.clone());
        }
        self.save(&catalog)
    }

    /// 增量删除单个会话（默认回退为全量读写，SQLite 实现为 O(1) 单行软删除）。
    fn delete_session(&self, id: SessionId) -> Result<(), AppError> {
        let mut catalog = self.load()?;
        let before = catalog.sessions.len();
        catalog.sessions.retain(|s| s.id != id);
        if catalog.sessions.len() != before {
            self.save(&catalog)?;
        }
        Ok(())
    }

    /// 增量插入或更新单个文件夹（默认回退为全量读写，SQLite 实现为 O(1) 单行更新）。
    fn upsert_folder(&self, folder: &SessionFolder, _sort_order: usize) -> Result<(), AppError> {
        let mut catalog = self.load()?;
        if let Some(slot) = catalog.folders.iter_mut().find(|f| f.id == folder.id) {
            *slot = folder.clone();
        } else {
            catalog.folders.push(folder.clone());
        }
        self.save(&catalog)
    }

    /// 增量删除单个文件夹（默认回退为全量读写，SQLite 实现为 O(1) 单行软删除）。
    fn delete_folder(&self, id: FolderId) -> Result<(), AppError> {
        let mut catalog = self.load()?;
        let before = catalog.folders.len();
        catalog.folders.retain(|f| f.id != id);
        if catalog.folders.len() != before {
            self.save(&catalog)?;
        }
        Ok(())
    }
}

/// Git 项目登记表存储（项目 + 分组一起读写）。
///
/// 设计原理（Why）：与会话目录分文件存放——Git 项目记的是本机绝对路径，
/// 跟着会话目录一起同步到另一台机器只会得到一堆失效条目；分开后备份/合并
/// 逻辑不需要为它新增一种载荷，删除会话也不会连带丢项目。
/// 载荷用 [`GitRegistry`] 而不是裸 `Vec<GitProject>`：分组和项目必须同一次落盘，
/// 分两次写就会出现「分组已更新、项目的 `folder_id` 还指着旧表」的撕裂状态。
pub trait GitProjectStore: Send + Sync {
    fn load(&self) -> Result<GitRegistry, AppError>;
    fn save(&self, registry: &GitRegistry) -> Result<(), AppError>;
}

pub trait SettingsStore: Send + Sync {
    fn load(&self) -> Result<AppSettings, AppError>;
    fn save(&self, settings: &AppSettings) -> Result<(), AppError>;
}

/// 会话目录备份服务。
///
/// UI 只感知“导出/导入到某路径”，文件格式、是否加密与口令校验由实现层
/// 负责；这样测试中可注入内存实现，也避免界面 crate 直接依赖密码学库。
///
/// 加密与否由选项里有没有口令表达：明文备份是普通 JSON/YAML，加密备份是
/// 带口令信封的文件，两者互斥。
pub trait BackupService: Send + Sync {
    /// 将目录快照写入指定路径。
    ///
    /// # Errors
    /// 口令为空、钥匙串不可用、写盘失败或加密失败时返回 `AppError`。
    fn export(
        &self,
        path: &Path,
        catalog: &SessionCatalog,
        options: &BackupExportOptions,
    ) -> Result<BackupExportReport, AppError>;

    /// 从指定路径读取目录快照。
    ///
    /// # Errors
    /// 文件不可读、口令错误、格式不兼容或完整性校验失败时返回 `AppError`。
    fn import(
        &self,
        path: &Path,
        options: &BackupImportOptions,
    ) -> Result<BackupDocument, AppError>;

    /// 把备份携带的口令写回本机钥匙串。
    ///
    /// 本机已存在的同名口令一律保留，不做覆盖：导入备份不应改掉本机正在
    /// 使用的密码。
    ///
    /// # Errors
    /// 钥匙串整体不可用时返回 `AppError`；个别条目写入失败只计入统计。
    fn restore_secrets(&self, secrets: &[BackupSecret]) -> Result<SecretRestoreReport, AppError>;
}

/// 命令历史的读写契约。
///
/// 与 `SessionStore` 分开：历史是"用过什么"，会话目录是"有哪些机器"，
/// 体积与生命周期都不同，混在一个文件里会让每敲一条命令都重写整份会话库。
pub trait HistoryStore: Send + Sync {
    /// 读取历史；实现方对损坏与缺失一律降级成空表，不让应用起不来。
    fn load(&self) -> Vec<String>;

    /// 覆盖式保存整份历史。
    ///
    /// # Errors
    /// 目录创建、序列化或原子改名失败时返回底层错误；调用方（界面）只记提示，
    /// 写盘失败不影响本次会话的使用。
    fn save(&self, commands: &[String]) -> Result<(), AppError>;
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &SecretKey) -> Result<Option<Zeroizing<String>>, AppError>;
    fn set(&self, key: &SecretKey, secret: &str) -> Result<(), AppError>;
    fn delete(&self, key: &SecretKey) -> Result<(), AppError>;
}
