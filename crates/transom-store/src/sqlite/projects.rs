//! 基于 SQLite 的 Git 项目与 API 项目仓储实现。

use rusqlite::params;
use std::collections::HashSet;
use transom_api::{API_SCHEMA_VERSION, ApiProject, ApiProjectStore, ApiRegistry};
use transom_core::{AppError, ErrorCode, GitFolder, GitProject, GitProjectStore, GitRegistry};

use crate::db::{ChangeOp, DbHandle};

/// SQLite 实现的本机 Git 项目仓储（含本机绝对路径，不写入 `change_log`）。
pub struct SqliteGitProjectStore {
    db: DbHandle,
}

impl SqliteGitProjectStore {
    /// 使用共享数据库句柄构造 Git 项目仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl GitProjectStore for SqliteGitProjectStore {
    fn load(&self) -> Result<GitRegistry, AppError> {
        self.db.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT id, data_json FROM git_projects ORDER BY rowid ASC")
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut registry = GitRegistry::default();
            for item in rows {
                let (id, json) = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                if id.starts_with("folder:") {
                    if let Ok(folder) = serde_json::from_str::<GitFolder>(&json) {
                        registry.folders.push(folder);
                    }
                } else if let Ok(project) = serde_json::from_str::<GitProject>(&json) {
                    registry.projects.push(project);
                }
            }
            Ok(registry)
        })
    }

    fn save(&self, registry: &GitRegistry) -> Result<(), AppError> {
        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            uow.execute("DELETE FROM git_projects", [])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut stmt = uow
                .prepare(
                    "INSERT INTO git_projects (id, path, name, data_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            for folder in &registry.folders {
                let id = format!("folder:{}", folder.id);
                let json = serde_json::to_string(folder)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                stmt.execute(params![id, id, folder.name, json, now_ms])
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            }
            for project in &registry.projects {
                let id = format!("project:{}", project.id);
                let json = serde_json::to_string(project)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                let path_str = project.path.display().to_string();
                let name = project
                    .label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        project
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(path_str.as_str())
                    });
                stmt.execute(params![id, path_str, name, json, now_ms])
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            }
            Ok(())
        })
    }
}

/// SQLite 实现的 API 项目仓储（参与跨设备同步，写入 `change_log` 与软删除墓碑）。
pub struct SqliteApiProjectStore {
    db: DbHandle,
}

impl SqliteApiProjectStore {
    /// 使用共享数据库句柄构造 API 项目仓储。
    pub fn new(db: DbHandle) -> Self {
        Self { db }
    }
}

impl ApiProjectStore for SqliteApiProjectStore {
    fn load(&self) -> Result<ApiRegistry, AppError> {
        self.db.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data_json FROM api_projects WHERE deleted_at_ms IS NULL ORDER BY rowid ASC",
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            let mut projects = Vec::new();
            for item in rows {
                let json = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let project: ApiProject = serde_json::from_str(&json)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                projects.push(project);
            }
            Ok(ApiRegistry {
                version: API_SCHEMA_VERSION,
                projects,
            })
        })
    }

    fn save(&self, registry: &ApiRegistry) -> Result<(), AppError> {
        self.db.write(|uow| {
            let now_ms = uow.now_ms();
            let mut existing_ids = HashSet::new();
            {
                let mut stmt = uow
                    .prepare("SELECT id FROM api_projects WHERE deleted_at_ms IS NULL")
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for id in rows.flatten() {
                    existing_ids.insert(id);
                }
            }

            let mut active_ids = HashSet::with_capacity(registry.projects.len());
            for project in &registry.projects {
                let id = project.id.to_string();
                active_ids.insert(id.clone());
                let json = serde_json::to_string(project)
                    .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                let rev = uow.next_revision()?;
                uow.execute(
                    "INSERT INTO api_projects (id, name, data_json, revision, updated_at_ms, deleted_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL)
                     ON CONFLICT(id) DO UPDATE SET
                       name = excluded.name,
                       data_json = excluded.data_json,
                       revision = excluded.revision,
                       updated_at_ms = excluded.updated_at_ms,
                       deleted_at_ms = NULL",
                    params![id, project.name, json, rev, now_ms],
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                uow.record_change("api_project", &id, ChangeOp::Upsert, rev, &json)?;
            }

            for deleted_id in existing_ids.difference(&active_ids) {
                let rev = uow.next_revision()?;
                uow.execute(
                    "UPDATE api_projects SET deleted_at_ms = ?1, updated_at_ms = ?1, revision = ?2 WHERE id = ?3",
                    params![now_ms, rev, deleted_id],
                )
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                uow.record_change("api_project", deleted_id, ChangeOp::Delete, rev, "")?;
            }
            Ok(())
        })
    }
}
