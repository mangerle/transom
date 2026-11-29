//! Git 离线搁置项（Shelf）的文件资产仓储实现。
//!
//! 设计原理（Why）：
//! - 搁置项包含完整 `git diff` 补丁文本，可能体积较大，保留在 `shelf/<project_id>.json`
//!   文件资产目录中而非塞入 SQLite；
//! - 由 `StorageService` 统一构造 `ShelfAssetStore` 并经 `ShelfRepository` Trait 注入控制器，
//!   消除自由函数对全局 `paths::shelf_dir()` 的隐式依赖，确保测试沙箱可隔离。

use std::fs;
use std::path::PathBuf;

use transom_core::{AppError, ErrorCode, ShelfEntry};

use crate::file_io::{read_json, write_json};

const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ShelfStoreFile {
    #[serde(default = "schema_version")]
    version: u32,
    #[serde(default)]
    shelves: Vec<ShelfEntry>,
}

fn schema_version() -> u32 {
    SCHEMA_VERSION
}

/// Git 离线搁置项仓储接口。
pub trait ShelfRepository: Send + Sync {
    /// 读取指定项目的全部离线搁置项。
    fn load_project_shelves(&self, project_id: &str) -> Result<Vec<ShelfEntry>, AppError>;
    /// 保存指定项目的全部离线搁置项。
    fn save_project_shelves(
        &self,
        project_id: &str,
        shelves: &[ShelfEntry],
    ) -> Result<(), AppError>;
}

/// 基于受管目录的 Git 离线搁置项文件资产仓储。
#[derive(Clone, Debug)]
pub struct ShelfAssetStore {
    dir: PathBuf,
}

impl ShelfAssetStore {
    /// 使用指定搁置项目录构造文件资产仓储。
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn project_file_path(&self, project_id: &str) -> Result<PathBuf, AppError> {
        let trimmed = project_id.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
        {
            return Err(AppError::with_detail(
                ErrorCode::Configuration,
                format!("非法的项目搁置集标识: {project_id}"),
            ));
        }
        Ok(self.dir.join(format!("{trimmed}.json")))
    }
}

impl ShelfRepository for ShelfAssetStore {
    fn load_project_shelves(&self, project_id: &str) -> Result<Vec<ShelfEntry>, AppError> {
        let path = self.project_file_path(project_id)?;
        let Some(file) = read_json::<ShelfStoreFile>(&path)? else {
            return Ok(Vec::new());
        };
        Ok(file.shelves)
    }

    fn save_project_shelves(
        &self,
        project_id: &str,
        shelves: &[ShelfEntry],
    ) -> Result<(), AppError> {
        let path = self.project_file_path(project_id)?;
        if !self.dir.exists() {
            fs::create_dir_all(&self.dir).map_err(|err| {
                AppError::with_detail(
                    ErrorCode::Io,
                    format!("创建搁置集目录失败（{}）: {err}", self.dir.display()),
                )
            })?;
        }
        let file = ShelfStoreFile {
            version: SCHEMA_VERSION,
            shelves: shelves.to_vec(),
        };
        write_json(&path, &file)
    }
}

#[cfg(test)]
mod tests {
    use super::{ShelfAssetStore, ShelfRepository};
    use tempfile::tempdir;
    use transom_core::ShelfEntry;

    #[test]
    fn shelf_asset_store_isolates_root_and_rejects_traversal() {
        let dir = tempdir().expect("创建临时目录失败");
        let store = ShelfAssetStore::new(dir.path().join("shelf"));
        assert!(store.load_project_shelves("../evil").is_err());
        assert!(
            store
                .load_project_shelves("p1")
                .expect("读取空表失败")
                .is_empty()
        );

        let entry = ShelfEntry {
            id: "s1".to_owned(),
            name: "wip".to_owned(),
            branch: "main".to_owned(),
            created_at: "2026-11-29 12:00:00".to_owned(),
            files: vec!["src/lib.rs".to_owned()],
            patch: "diff --git a/src/lib.rs b/src/lib.rs".to_owned(),
        };
        store
            .save_project_shelves("p1", &[entry])
            .expect("保存失败");
        assert!(dir.path().join("shelf").join("p1.json").is_file());
        assert_eq!(store.load_project_shelves("p1").expect("读取失败").len(), 1);
    }
}
