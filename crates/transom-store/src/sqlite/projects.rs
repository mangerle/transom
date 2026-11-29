//! 基于 SQLite 的 Git 项目与 API 项目仓储实现。

use rusqlite::params;
use std::collections::HashSet;
use transom_api::{API_SCHEMA_VERSION, ApiProject, ApiProjectStore, ApiRegistry};
use transom_core::{AppError, ErrorCode, GitFolder, GitProject, GitProjectStore, GitRegistry};

use super::sync_helpers::{load_active_id_set, ser_err, soft_delete_missing_entities};
use crate::db::{ChangeOp, DbHandle, map_sql_err};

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
            let mut folders = Vec::new();
            {
                let mut stmt = conn
                    .prepare("SELECT data_json FROM git_folders ORDER BY sort_order ASC, rowid ASC")
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for item in rows {
                    let json = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    let folder: GitFolder = serde_json::from_str(&json)
                        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                    folders.push(folder);
                }
            }

            let mut projects = Vec::new();
            {
                let mut stmt = conn
                    .prepare("SELECT data_json FROM git_projects ORDER BY rowid ASC")
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let rows = stmt
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                for item in rows {
                    let json = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                    let project: GitProject = serde_json::from_str(&json)
                        .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
                    projects.push(project);
                }
            }

            Ok(GitRegistry { projects, folders })
        })
    }

    fn save(&self, registry: &GitRegistry) -> Result<(), AppError> {
        self.db.write(|uow| {
            save_git_folders(uow, &registry.folders)?;
            save_git_projects(uow, &registry.projects)
        })
    }
}

fn save_git_folders(uow: &crate::db::UnitOfWork<'_>, folders: &[GitFolder]) -> Result<(), AppError> {
    use std::collections::HashMap;
    let now_ms = uow.now_ms();
    let mut existing: HashMap<String, (i64, String)> = HashMap::new();
    {
        let mut stmt = uow
            .prepare("SELECT id, sort_order, data_json FROM git_folders")
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for item in rows {
            let (id, order, json) = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            existing.insert(id, (order, json));
        }
    }

    let mut active_ids = HashSet::with_capacity(folders.len());
    {
        let mut upsert = uow
            .prepare_cached(
                "INSERT INTO git_folders (id, name, sort_order, data_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   name = excluded.name,
                   sort_order = excluded.sort_order,
                   data_json = excluded.data_json,
                   updated_at_ms = excluded.updated_at_ms",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for (idx, folder) in folders.iter().enumerate() {
            let id = folder.id.to_string();
            let sort_order = idx as i64;
            let json = serde_json::to_string(folder)
                .map_err(|e| AppError::with_detail(ErrorCode::Configuration, e.to_string()))?;
            active_ids.insert(id.clone());
            if existing
                .get(&id)
                .is_some_and(|(old_order, old_json)| *old_order == sort_order && old_json == &json)
            {
                continue;
            }
            upsert
                .execute(params![id, folder.name, sort_order, json, now_ms])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        }
    }

    let mut del = uow
        .prepare_cached("DELETE FROM git_folders WHERE id = ?1")
        .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    for id in existing.keys().filter(|id| !active_ids.contains(*id)) {
        del.execute([id])
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    }
    Ok(())
}

fn save_git_projects(
    uow: &crate::db::UnitOfWork<'_>,
    projects: &[GitProject],
) -> Result<(), AppError> {
    use std::collections::HashMap;
    let now_ms = uow.now_ms();
    let mut existing: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = uow
            .prepare("SELECT id, data_json FROM git_projects")
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for item in rows {
            let (id, json) = item.map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
            existing.insert(id, json);
        }
    }

    let mut active_ids = HashSet::with_capacity(projects.len());
    {
        let mut upsert = uow
            .prepare_cached(
                "INSERT INTO git_projects (id, path, name, data_json, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                   path = excluded.path,
                   name = excluded.name,
                   data_json = excluded.data_json,
                   updated_at_ms = excluded.updated_at_ms",
            )
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        for project in projects {
            let id = project.id.to_string();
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
            active_ids.insert(id.clone());
            if existing.get(&id).is_some_and(|old_json| old_json == &json) {
                continue;
            }
            upsert
                .execute(params![id, path_str, name, json, now_ms])
                .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
        }
    }

    let mut del = uow
        .prepare_cached("DELETE FROM git_projects WHERE id = ?1")
        .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    for id in existing.keys().filter(|id| !active_ids.contains(*id)) {
        del.execute([id])
            .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
    }
    Ok(())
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
            let existing_ids = load_active_id_set(uow, "api_projects")?;
            let mut active_ids = HashSet::with_capacity(registry.projects.len());
            {
                let mut select_json = uow
                    .prepare_cached("SELECT data_json FROM api_projects WHERE id = ?1")
                    .map_err(|e| map_sql_err("准备查询 API 项目语句", e))?;
                let mut upsert = uow
                    .prepare_cached(
                        "INSERT INTO api_projects (id, name, data_json, revision, updated_at_ms, deleted_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, NULL)
                         ON CONFLICT(id) DO UPDATE SET
                           name = excluded.name,
                           data_json = excluded.data_json,
                           revision = excluded.revision,
                           updated_at_ms = excluded.updated_at_ms,
                           deleted_at_ms = NULL",
                    )
                    .map_err(|e| map_sql_err("准备写入 API 项目语句", e))?;
                for project in &registry.projects {
                    let id = project.id.to_string();
                    active_ids.insert(id.clone());
                    let json = serde_json::to_string(project)
                        .map_err(|e| ser_err("序列化 API 项目", e))?;
                    let old_json: Option<String> = rusqlite::OptionalExtension::optional(
                        select_json.query_row([&id], |r| r.get(0)),
                    )
                    .map_err(|e| map_sql_err("读取现有 API 项目", e))?;
                    if old_json.as_deref() == Some(json.as_str()) {
                        continue;
                    }
                    let rev = uow.next_revision()?;
                    upsert
                        .execute(params![id, project.name, json, rev, now_ms])
                        .map_err(|e| map_sql_err("写入 API 项目", e))?;
                    uow.record_change("api_project", &id, ChangeOp::Upsert, rev, &json)?;
                }
            }

            soft_delete_missing_entities(
                uow,
                "api_projects",
                "api_project",
                existing_ids.difference(&active_ids),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteGitProjectStore;
    use crate::db::DbHandle;
    use std::path::PathBuf;
    use transom_core::{
        AppError, ErrorCode, GitFolder, GitFolderId, GitProject, GitProjectId, GitProjectStore,
        GitRegistry, SessionColor, SessionIcon,
    };

    #[test]
    fn sqlite_git_store_separates_folders_and_diffs_updates() {
        let db = DbHandle::open_in_memory().expect("初始化内存库失败");
        let store = SqliteGitProjectStore::new(db.clone());
        let folder_id = GitFolderId::new();
        let proj_id = GitProjectId::new();
        let registry = GitRegistry {
            folders: vec![GitFolder {
                id: folder_id,
                name: "工作区".to_owned(),
                collapsed: false,
            }],
            projects: vec![GitProject {
                id: proj_id,
                path: PathBuf::from("/tmp/repo-a"),
                label: None,
                folder_id: Some(folder_id),
                icon: SessionIcon::Auto,
                color: SessionColor::default(),
                added_at: 1_700_000_000,
            }],
        };

        store.save(&registry).expect("首次保存失败");
        let loaded = store.load().expect("读取失败");
        assert_eq!(loaded.folders.len(), 1);
        assert_eq!(loaded.projects.len(), 1);
        assert_eq!(loaded.projects[0].label, None);

        // 验证分组已落在独立 git_folders 表，而非混入 git_projects 表。
        let (folders_cnt, projects_cnt): (i64, i64) = db
            .read(|c| {
                let f = c
                    .query_row("SELECT COUNT(*) FROM git_folders", [], |r| r.get(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                let p = c
                    .query_row("SELECT COUNT(*) FROM git_projects", [], |r| r.get(0))
                    .map_err(|e| AppError::with_detail(ErrorCode::Io, e.to_string()))?;
                Ok((f, p))
            })
            .expect("查询表计数失败");
        assert_eq!((folders_cnt, projects_cnt), (1, 1));

        // 差集删除测试
        let mut updated = loaded;
        updated.projects.clear();
        store.save(&updated).expect("更新保存失败");
        let reloaded = store.load().expect("重读失败");
        assert_eq!(reloaded.folders.len(), 1);
        assert!(reloaded.projects.is_empty());
    }
}
