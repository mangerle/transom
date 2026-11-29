//! 专用本地文件资产仓储：主题、Compose 编排、会话录制与审计目录。
//!
//! 设计原理（Why）：
//! - 这些资产属于大体积文件或独立格式文件，不适合强行塞进 SQLite 业务表，
//!   但其目录归属、防穿越校验、原子写入与扫描/删除必须收归存储层；
//! - 上层仅通过仓储 Trait（`ThemeRepository`、`ComposeRepository`、`RecordingRepository`、
//!   `AuditRepository`）交互，支持测试替身与后续存储策略演进。

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use transom_core::{AppError, ErrorCode};
use transom_platform::paths::sanitize_audit_label;

use crate::write_atomic;

/// 录制目录扫描返回的轻量文件元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingFileMeta {
    pub path: PathBuf,
    pub file_name: String,
    pub modified_display: String,
}

/// 审计日志目录扫描返回的条目元数据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditLogRecord {
    pub path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    pub modified_display: String,
}

/// 用户主题资产仓储接口。
pub trait ThemeRepository: Send + Sync {
    /// 返回受管主题目录（供底层文件监听组件挂载）。
    fn dir(&self) -> &Path;
    /// 确保主题目录存在。
    fn ensure_dir(&self) -> Result<(), AppError>;
    /// 将内置主题同步写入受管目录（跳过用户已修改 `author` 的文件）。
    fn sync_managed_themes(&self, files: &[(&str, &str)]);
    /// 读取目录内全部自定义 `.json` 主题文件内容。
    fn list_theme_contents(&self) -> Vec<String>;
    /// 原子保存用户主题 JSON 文件，返回保存路径。
    fn save_theme_file(&self, file_stem: &str, content: &str) -> Result<PathBuf, AppError>;
}

/// 应用托管的 Compose YAML 资产仓储接口。
pub trait ComposeRepository: Send + Sync {
    /// 创建新的受管 Compose 文件，返回落盘路径。
    fn create_compose_file(&self, filename: &str, content: &str) -> Result<PathBuf, AppError>;
    /// 从外部路径导入 Compose 文件到受管目录，返回目标路径。
    fn import_compose_file(&self, src: &Path, filename: &str) -> Result<PathBuf, AppError>;
    /// 判断已规范化的路径是否位于受管 Compose 目录内。
    fn is_managed_path(&self, canonical_path: &Path) -> bool;
}

/// 会话脚本录制（`.cast`）资产仓储接口。
pub trait RecordingRepository: Send + Sync {
    /// 扫描录制目录并返回全部 `.cast` 文件元数据。
    fn list_recordings(&self) -> Vec<RecordingFileMeta>;
    /// 确保录制目录存在并生成安全的 `.cast` 目标文件路径。
    fn prepare_recording_path(&self, file_name: &str) -> Result<PathBuf, AppError>;
}

/// 会话终端输出审计资产仓储接口。
pub trait AuditRepository: Send + Sync {
    /// 返回受管审计目录（供设置页打开目录等显式入口使用）。
    fn dir(&self) -> &Path;
    /// 扫描审计目录并按会话过滤返回条目。
    fn list_entries(
        &self,
        session_name: Option<&str>,
        host: Option<&str>,
        show_all: bool,
    ) -> Vec<AuditLogRecord>;
    /// 在沙箱校验后读取指定审计日志前缀字节，返回 `(内容字节, 是否被截断)`。
    fn read_raw_limited(&self, path: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool), AppError>;
    /// 在沙箱校验后删除指定审计日志文件。
    fn delete_log(&self, path: &Path) -> Result<(), AppError>;
}

/// 用户主题目录资产仓储实现。
#[derive(Clone, Debug)]
pub struct ThemeAssetStore {
    dir: PathBuf,
}

impl ThemeAssetStore {
    /// 使用指定主题目录构造仓储。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl ThemeRepository for ThemeAssetStore {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn ensure_dir(&self) -> Result<(), AppError> {
        fs::create_dir_all(&self.dir).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("创建用户主题目录失败（{}）: {error}", self.dir.display()),
            )
        })
    }

    fn sync_managed_themes(&self, files: &[(&str, &str)]) {
        for (file_name, content) in files {
            let Ok(safe_name) = sanitize_single_segment(file_name) else {
                continue;
            };
            let path = self.dir.join(safe_name);
            if let Ok(existing) = fs::read_to_string(&path)
                && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&existing)
                && doc.get("author").and_then(|author| author.as_str()) != Some("transom")
            {
                continue;
            }
            if let Err(error) = fs::write(&path, content) {
                log::warn!(
                    "写入内置主题文件失败，热重载后该主题将不可见，文件: {}，原因: {error}",
                    path.display()
                );
            }
        }
    }

    fn list_theme_contents(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut contents = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("json")
                && let Ok(raw) = fs::read_to_string(&path)
            {
                contents.push(raw);
            }
        }
        contents
    }

    fn save_theme_file(&self, file_stem: &str, content: &str) -> Result<PathBuf, AppError> {
        let safe_stem = sanitize_single_segment(file_stem)?;
        let path = self.dir.join(format!("{safe_stem}.json"));
        write_atomic(&path, content.as_bytes())?;
        Ok(path)
    }
}

/// 应用托管的 Compose YAML 资产仓储实现。
#[derive(Clone, Debug)]
pub struct ComposeAssetStore {
    dir: PathBuf,
}

impl ComposeAssetStore {
    /// 使用指定 Compose 目录构造仓储。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl ComposeRepository for ComposeAssetStore {
    fn create_compose_file(&self, filename: &str, content: &str) -> Result<PathBuf, AppError> {
        let safe_name = sanitize_single_segment(filename)?;
        let path = self.dir.join(safe_name);
        write_atomic(&path, content.as_bytes())?;
        Ok(path)
    }

    fn import_compose_file(&self, src: &Path, filename: &str) -> Result<PathBuf, AppError> {
        let safe_name = sanitize_single_segment(filename)?;
        fs::create_dir_all(&self.dir).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!(
                    "创建 Compose 托管目录失败（{}）: {error}",
                    self.dir.display()
                ),
            )
        })?;
        let destination = self.dir.join(safe_name);
        fs::copy(src, &destination).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!(
                    "导入 Compose 文件失败（{} -> {}）: {error}",
                    src.display(),
                    destination.display()
                ),
            )
        })?;
        Ok(destination)
    }

    fn is_managed_path(&self, canonical_path: &Path) -> bool {
        self.dir
            .canonicalize()
            .ok()
            .is_some_and(|root| canonical_path.starts_with(root))
    }
}

/// 会话脚本录制（`.cast`）资产仓储实现。
#[derive(Clone, Debug)]
pub struct RecordingAssetStore {
    dir: PathBuf,
}

impl RecordingAssetStore {
    /// 使用指定录制目录构造仓储。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl RecordingRepository for RecordingAssetStore {
    fn list_recordings(&self) -> Vec<RecordingFileMeta> {
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("cast") {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned();
            let modified_display = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(|time| {
                    let dt: DateTime<Local> = time.into();
                    dt.format("%Y-%m-%d %H:%M").to_string()
                })
                .unwrap_or_default();
            files.push(RecordingFileMeta {
                path,
                file_name,
                modified_display,
            });
        }
        files
    }

    fn prepare_recording_path(&self, file_name: &str) -> Result<PathBuf, AppError> {
        let safe_name = sanitize_single_segment(file_name)?;
        fs::create_dir_all(&self.dir).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("创建脚本录制目录失败（{}）: {error}", self.dir.display()),
            )
        })?;
        Ok(self.dir.join(safe_name))
    }
}

/// 会话终端输出审计资产仓储实现。
#[derive(Clone, Debug)]
pub struct AuditAssetStore {
    dir: PathBuf,
}

impl AuditAssetStore {
    /// 使用指定审计目录构造仓储。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn verify_inside_root(&self, path: &Path) -> Result<PathBuf, AppError> {
        let canon_root = fs::canonicalize(&self.dir).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("审计目录不存在（{}）: {error}", self.dir.display()),
            )
        })?;
        let canon_target = fs::canonicalize(path).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("无法定位审计日志文件（{}）: {error}", path.display()),
            )
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err(AppError::with_detail(
                ErrorCode::Configuration,
                format!("拒绝访问受管审计目录之外的路径: {}", path.display()),
            ));
        }
        Ok(canon_target)
    }
}

impl AuditRepository for AuditAssetStore {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn list_entries(
        &self,
        session_name: Option<&str>,
        host: Option<&str>,
        show_all: bool,
    ) -> Vec<AuditLogRecord> {
        let mut entries = Vec::new();
        let Ok(read_dir) = fs::read_dir(&self.dir) else {
            return entries;
        };
        let prefix = if !show_all && let (Some(name), Some(host)) = (session_name, host) {
            Some(format!(
                "{}-{}",
                sanitize_audit_label(name),
                sanitize_audit_label(host)
            ))
        } else {
            None
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned();
            if let Some(prefix) = &prefix
                && !file_name.starts_with(prefix)
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified_display = meta
                .modified()
                .ok()
                .map(|time| {
                    let dt: DateTime<Local> = time.into();
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                })
                .unwrap_or_else(|| "-".to_owned());
            entries.push(AuditLogRecord {
                path,
                file_name,
                size_bytes: meta.len(),
                modified_display,
            });
        }
        entries.sort_by(|a, b| b.file_name.cmp(&a.file_name));
        entries
    }

    fn read_raw_limited(&self, path: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool), AppError> {
        let canon = self.verify_inside_root(path)?;
        let mut file = fs::File::open(&canon).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("打开审计日志失败（{}）: {error}", canon.display()),
            )
        })?;
        let mut buffer = Vec::new();
        (&mut file)
            .take((max_bytes + 1) as u64)
            .read_to_end(&mut buffer)
            .map_err(|error| {
                AppError::with_detail(
                    ErrorCode::Io,
                    format!("读取审计日志失败（{}）: {error}", canon.display()),
                )
            })?;
        let truncated = buffer.len() > max_bytes;
        if truncated {
            buffer.truncate(max_bytes);
        }
        Ok((buffer, truncated))
    }

    fn delete_log(&self, path: &Path) -> Result<(), AppError> {
        let canon = self.verify_inside_root(path)?;
        fs::remove_file(&canon).map_err(|error| {
            AppError::with_detail(
                ErrorCode::Io,
                format!("删除审计日志失败（{}）: {error}", canon.display()),
            )
        })
    }
}

fn sanitize_single_segment(name: &str) -> Result<&str, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err(AppError::with_detail(
            ErrorCode::Configuration,
            format!("非法的资产文件名: {name}"),
        ));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::{
        AuditAssetStore, AuditRepository, ComposeAssetStore, ComposeRepository,
        RecordingAssetStore, RecordingRepository, ThemeAssetStore, ThemeRepository,
    };
    use tempfile::tempdir;

    #[test]
    fn theme_and_compose_stores_reject_path_traversal() {
        let dir = tempdir().expect("创建临时目录失败");
        let themes = ThemeAssetStore::new(dir.path().join("themes"));
        assert!(themes.save_theme_file("../evil", "{}").is_err());
        let saved = themes
            .save_theme_file("custom-dark", "{\"name\":\"custom-dark\"}")
            .expect("合法主题名应保存成功");
        assert!(saved.starts_with(dir.path().join("themes")));
        assert_eq!(themes.list_theme_contents().len(), 1);

        let compose = ComposeAssetStore::new(dir.path().join("compose"));
        assert!(compose.create_compose_file("a/b.yaml", "").is_err());
        let created = compose
            .create_compose_file("demo.yaml", "services: {}")
            .expect("合法 Compose 文件应创建成功");
        let canon = created.canonicalize().expect("规范化路径失败");
        assert!(compose.is_managed_path(&canon));
    }

    #[test]
    fn recording_store_creates_dir_and_rejects_traversal() {
        let dir = tempdir().expect("创建临时目录失败");
        let recordings = RecordingAssetStore::new(dir.path().join("recordings"));
        assert!(recordings.prepare_recording_path("../bad.cast").is_err());
        let target = recordings
            .prepare_recording_path("session.cast")
            .expect("应生成合法录制路径");
        assert!(target.parent().expect("应有父目录").exists());
        assert_eq!(target, dir.path().join("recordings").join("session.cast"));
        std::fs::write(&target, "cast-header").expect("写入测试录制失败");
        assert_eq!(recordings.list_recordings().len(), 1);
    }

    #[test]
    fn audit_store_enforces_sandbox_on_read_and_delete() {
        let dir = tempdir().expect("创建临时目录失败");
        let audit_dir = dir.path().join("audit");
        std::fs::create_dir_all(&audit_dir).expect("创建审计目录失败");
        let outside = dir.path().join("secret.log");
        std::fs::write(&outside, "top-secret").expect("写入外部文件失败");
        let store = AuditAssetStore::new(audit_dir);
        assert!(store.read_raw_limited(&outside, 1024).is_err());
        assert!(store.delete_log(&outside).is_err());
    }
}
