//! AI 三层记忆、自定义技能目录、审计日志与 Token 用量统计持久化。

use chrono::{DateTime, Local, TimeZone};
use rusqlite::{OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use transom_ai_contracts::{
    AiError, MAX_MEMORY_BYTES, MemorySnapshot, SkillDefinition, delete_custom_skill,
    import_skill_from_path, read_memory_file_limited, resolve_sandbox_path, save_custom_skill,
};

use super::{AiStore, resolve_id_file_path};
use crate::db::map_sql_err;
use crate::file_io::write_atomic;

const MAX_TOOL_OUTPUT_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;

fn validate_artifact_id(output_id: &str) -> Result<(), AiError> {
    if output_id.is_empty()
        || output_id.len() > 64
        || !output_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(AiError::StorageFailed {
            target: "tool_output_artifact".to_owned(),
            reason: format!("非法工具输出句柄: {output_id}"),
        });
    }
    Ok(())
}

impl AiStore {
    /// 持久化超长工具输出工件（脱敏后的正文与工具名），供重启后按 output_id 恢复读取。
    pub fn save_tool_output_artifact(
        &self,
        output_id: &str,
        tool_name: &str,
        text: &str,
    ) -> Result<(), AiError> {
        validate_artifact_id(output_id)?;
        let payload = serde_json::to_vec(&serde_json::json!({
            "tool_name": tool_name,
            "text": text,
        }))
        .map_err(|err| AiError::StorageFailed {
            target: format!("tool_output_artifact:{output_id}"),
            reason: err.to_string(),
        })?;
        if payload.len() > MAX_TOOL_OUTPUT_ARTIFACT_BYTES {
            return Err(AiError::StorageFailed {
                target: format!("tool_output_artifact:{output_id}"),
                reason: format!("工具输出工件超过体积上限: {} 字节", payload.len()),
            });
        }
        let root = self.root.join("tool-outputs");
        let relative = format!("{output_id}.json");
        let path = resolve_sandbox_path(&root, Path::new(&relative))?;
        write_atomic(&path, &payload).map_err(|err| AiError::StorageFailed {
            target: path.display().to_string(),
            reason: err.to_string(),
        })
    }

    /// 按 output_id 读取持久化工具输出工件；不存在返回 `None`。
    pub fn load_tool_output_artifact(
        &self,
        output_id: &str,
    ) -> Result<Option<(String, String)>, AiError> {
        validate_artifact_id(output_id)?;
        let root = self.root.join("tool-outputs");
        let relative = format!("{output_id}.json");
        let path = resolve_sandbox_path(&root, Path::new(&relative))?;
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(AiError::StorageFailed {
                    target: path.display().to_string(),
                    reason: err.to_string(),
                });
            }
        };
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|err| AiError::StorageFailed {
                target: path.display().to_string(),
                reason: err.to_string(),
            })?;
        let tool_name = value
            .get("tool_name")
            .and_then(|v| v.as_str())
            .unwrap_or("tool")
            .to_owned();
        let text = value
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned();
        Ok(Some((tool_name, text)))
    }

    /// 读取三层记忆中的全局记忆与指定主机记忆。
    pub fn load_memory(&self, host_id: Option<&str>) -> Result<MemorySnapshot, AiError> {
        let mem_root = self.root.join("memory");
        let global_path = resolve_sandbox_path(&mem_root, Path::new("global.md"))?;
        let global_markdown = read_memory_file_limited(&global_path)?;

        let host_markdown = if let Some(id) = host_id {
            let host_dir = mem_root.join("hosts");
            let host_path = resolve_id_file_path(&host_dir, id, "md")?;
            read_memory_file_limited(&host_path)?
        } else {
            String::new()
        };
        Ok(MemorySnapshot {
            global_markdown,
            host_markdown,
        })
    }

    /// 保存全局记忆 Markdown。
    pub fn save_global_memory(&self, markdown: &str) -> Result<(), AiError> {
        let mem_root = self.root.join("memory");
        let path = resolve_sandbox_path(&mem_root, Path::new("global.md"))?;
        ensure_memory_size(&path, markdown)?;
        write_atomic(&path, markdown.as_bytes()).map_err(|err| AiError::StorageFailed {
            target: path.display().to_string(),
            reason: err.to_string(),
        })
    }

    /// 保存指定主机的长期记忆 Markdown。
    pub fn save_host_memory(&self, host_id: &str, markdown: &str) -> Result<(), AiError> {
        let host_dir = self.root.join("memory").join("hosts");
        let path = resolve_id_file_path(&host_dir, host_id, "md")?;
        ensure_memory_size(&path, markdown)?;
        write_atomic(&path, markdown.as_bytes()).map_err(|err| AiError::StorageFailed {
            target: path.display().to_string(),
            reason: err.to_string(),
        })
    }

    /// 用户自定义技能目录（仅存储层内部使用）。
    pub(crate) fn custom_skills_dir(&self) -> PathBuf {
        self.root.join("skills")
    }

    /// 保存或更新自定义技能，并立即失效内存中的技能列表缓存。
    pub fn save_custom_skill(
        &self,
        skill_id: &str,
        title: &str,
        description: &str,
        tags: &[String],
        body: &str,
    ) -> Result<PathBuf, AiError> {
        let dir = self.custom_skills_dir();
        let saved = save_custom_skill(&dir, skill_id, title, description, tags, body)?;
        *self.skills_cache.lock() = None;
        Ok(saved)
    }

    /// 删除指定自定义技能，并立即失效内存中的技能列表缓存。
    pub fn delete_custom_skill(&self, skill_id: &str) -> Result<bool, AiError> {
        let dir = self.custom_skills_dir();
        let removed = delete_custom_skill(&dir, skill_id)?;
        if removed {
            *self.skills_cache.lock() = None;
        }
        Ok(removed)
    }

    /// 从外部路径导入技能到自定义技能库，并立即失效缓存。
    pub fn import_skill_from_path(&self, src: &Path) -> Result<SkillDefinition, AiError> {
        let dir = self.custom_skills_dir();
        let skill = import_skill_from_path(src, &dir)?;
        *self.skills_cache.lock() = None;
        Ok(skill)
    }

    /// 带目录 mtime 缓存地加载全部技能并应用禁用列表，避免每次提问重复扫描磁盘。
    pub fn load_skills_cached(
        &self,
        disabled_ids: &[String],
    ) -> Vec<transom_ai_contracts::SkillDefinition> {
        let dir = self.custom_skills_dir();
        let dir_mtime = fs::metadata(&dir).and_then(|m| m.modified()).ok();
        let mut skills = {
            let mut guard = self.skills_cache.lock();
            if let Some((cached_mtime, cached_list)) = guard.as_ref()
                && *cached_mtime == dir_mtime
            {
                cached_list.clone()
            } else {
                let loaded = transom_ai_contracts::load_all_skills(Some(&dir));
                *guard = Some((dir_mtime, loaded.clone()));
                loaded
            }
        };

        let disabled: std::collections::HashSet<String> = disabled_ids
            .iter()
            .map(|s| s.trim().trim_start_matches('/').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        for skill in &mut skills {
            let id_lc = skill.id.to_ascii_lowercase();
            let cmd_lc = skill.command.trim_start_matches('/').to_ascii_lowercase();
            skill.enabled = !disabled.contains(&id_lc) && !disabled.contains(&cmd_lc);
        }
        skills
    }

    /// 读取今日与本月累计 Token 用量（跨日/跨月自动归零）。
    ///
    /// # Errors
    /// 用量文件读取或反序列化失败时返回 [`AiError::StorageFailed`]。
    pub fn load_usage_totals(&self) -> Result<(u64, u64), AiError> {
        let _guard = self.usage_lock.lock();
        let (day, month) = current_day_and_month_keys();
        let mut totals = self.read_usage_totals()?;
        totals.rollover(&day, &month);
        Ok((totals.today_tokens, totals.month_tokens))
    }

    /// 累加本次推理消耗的 Token 并持久化到 `ai_usage_totals` 表。
    ///
    /// # Errors
    /// 读取旧统计或写入数据库失败时返回 [`AiError::StorageFailed`]。
    pub fn record_token_usage(&self, added_tokens: u64) -> Result<(u64, u64), AiError> {
        let _guard = self.usage_lock.lock();
        let (day, month) = current_day_and_month_keys();
        let mut totals = self.read_usage_totals()?;
        totals.rollover(&day, &month);
        if added_tokens > 0 {
            totals.today_tokens = totals.today_tokens.saturating_add(added_tokens);
            totals.month_tokens = totals.month_tokens.saturating_add(added_tokens);
            self.db
                .write(|uow| {
                    uow.execute(
                        "INSERT INTO ai_usage_totals (id, day_key, today_tokens, month_key, month_tokens, updated_at_ms)
                         VALUES (1, ?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(id) DO UPDATE SET
                           day_key = excluded.day_key,
                           today_tokens = excluded.today_tokens,
                           month_key = excluded.month_key,
                           month_tokens = excluded.month_tokens,
                           updated_at_ms = excluded.updated_at_ms",
                        params![
                            totals.day_key,
                            totals.today_tokens as i64,
                            totals.month_key,
                            totals.month_tokens as i64,
                            uow.now_ms(),
                        ],
                    )
                    .map_err(|err| map_sql_err("更新 AI 用量统计", err))?;
                    Ok(())
                })
                .map_err(|err| AiError::StorageFailed {
                    target: "ai_usage_totals".to_owned(),
                    reason: err.to_string(),
                })?;
        }
        Ok((totals.today_tokens, totals.month_tokens))
    }

    fn read_usage_totals(&self) -> Result<AiUsageTotals, AiError> {
        self.db
            .read(|conn| {
                let row: Option<(String, i64, String, i64)> = conn
                    .query_row(
                        "SELECT day_key, today_tokens, month_key, month_tokens FROM ai_usage_totals WHERE id = 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .optional()
                    .map_err(|err| map_sql_err("更新 AI 用量统计", err))?;
                Ok(match row {
                    Some((day_key, today, month_key, month)) => AiUsageTotals {
                        day_key,
                        today_tokens: today.max(0) as u64,
                        month_key,
                        month_tokens: month.max(0) as u64,
                    },
                    None => AiUsageTotals::default(),
                })
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_usage_totals".to_owned(),
                reason: err.to_string(),
            })
    }
}

fn ensure_memory_size(path: &Path, markdown: &str) -> Result<(), AiError> {
    if markdown.len() > MAX_MEMORY_BYTES {
        return Err(AiError::StorageFailed {
            target: path.display().to_string(),
            reason: format!(
                "记忆内容超过体积上限（实际 {} 字节，最大 {MAX_MEMORY_BYTES} 字节）",
                markdown.len()
            ),
        });
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AiUsageTotals {
    #[serde(default)]
    day_key: String,
    #[serde(default)]
    today_tokens: u64,
    #[serde(default)]
    month_key: String,
    #[serde(default)]
    month_tokens: u64,
}

impl AiUsageTotals {
    fn rollover(&mut self, day: &str, month: &str) {
        if self.day_key != day {
            self.day_key = day.to_owned();
            self.today_tokens = 0;
        }
        if self.month_key != month {
            self.month_key = month.to_owned();
            self.month_tokens = 0;
        }
    }
}

fn current_day_and_month_keys() -> (String, String) {
    day_and_month_keys_at(&Local::now())
}

fn day_and_month_keys_at<Tz>(now: &DateTime<Tz>) -> (String, String)
where
    Tz: TimeZone,
    Tz::Offset: std::fmt::Display,
{
    (
        now.format("%Y-%m-%d").to_string(),
        now.format("%Y-%m").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::AiStore;
    use super::{AiUsageTotals, day_and_month_keys_at};
    use chrono::{FixedOffset, TimeZone};

    #[test]
    fn memory_save_and_load_isolates_hosts() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        store
            .save_global_memory("优先使用 ss")
            .expect("保存全局记忆失败");
        store
            .save_host_memory("host-1", "Nginx 在 /etc/nginx")
            .expect("保存主机记忆失败");

        let snap = store.load_memory(Some("host-1")).expect("读取记忆失败");
        assert!(snap.global_markdown.contains("优先使用 ss"));
        assert!(snap.host_markdown.contains("Nginx"));

        let other = store
            .load_memory(Some("host-2"))
            .expect("读取空主机记忆失败");
        assert!(other.host_markdown.is_empty());
    }

    #[test]
    fn memory_save_rejects_content_over_limit() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let oversized = "x".repeat(transom_ai_contracts::MAX_MEMORY_BYTES + 1);
        assert!(store.save_global_memory(&oversized).is_err());
        assert!(store.save_host_memory("host-1", &oversized).is_err());
    }

    #[test]
    fn audit_log_persists_into_sqlite() {
        use transom_ai_contracts::{AiAuditEntry, ToolRisk};

        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        store
            .append_audit(&AiAuditEntry {
                timestamp: "2026-11-27T00:00:00Z".to_owned(),
                conversation_id: "conv-1".to_owned(),
                host_label: "host-1".to_owned(),
                tool_name: "remote_exec".to_owned(),
                risk: ToolRisk::SafeRead,
                summary: "uptime".to_owned(),
                approved: true,
                ok: true,
                duration_ms: 1,
            })
            .expect("写入审计失败");
        let count: i64 = store
            .db
            .read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM ai_audit_logs", [], |r| r.get(0))
                    .map_err(|err| {
                        transom_core::AppError::with_detail(
                            transom_core::ErrorCode::Io,
                            err.to_string(),
                        )
                    })
            })
            .expect("查询审计条数失败");
        assert_eq!(count, 1);
    }

    #[test]
    fn day_and_month_keys_follow_local_offset() {
        let offset = FixedOffset::east_opt(8 * 60 * 60).expect("固定时区应合法");
        let local_midnight = offset
            .with_ymd_and_hms(2026, 1, 1, 0, 30, 0)
            .single()
            .expect("本地时间应唯一");
        assert_eq!(
            day_and_month_keys_at(&local_midnight),
            ("2026-01-01".to_owned(), "2026-01".to_owned())
        );
    }

    #[test]
    fn usage_totals_accumulate_and_rollover_on_new_day_or_month() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        assert_eq!(store.load_usage_totals().expect("读取用量失败"), (0, 0));
        assert_eq!(
            store.record_token_usage(1_500).expect("记录用量失败"),
            (1_500, 1_500)
        );
        assert_eq!(
            store.record_token_usage(500).expect("记录用量失败"),
            (2_000, 2_000)
        );
        assert_eq!(
            store.load_usage_totals().expect("读取用量失败"),
            (2_000, 2_000)
        );

        let mut totals = AiUsageTotals {
            day_key: "1999-01-01".to_owned(),
            today_tokens: 999,
            month_key: "1999-01".to_owned(),
            month_tokens: 8_888,
        };
        totals.rollover("2026-11-26", "2026-11");
        assert_eq!(totals.today_tokens, 0);
        assert_eq!(totals.month_tokens, 0);
    }
    #[test]
    fn tool_output_artifact_roundtrips_and_rejects_invalid_ids() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        store
            .save_tool_output_artifact("out-1234abcd", "remote_exec", "完整输出")
            .expect("保存工具输出工件失败");
        let loaded = store
            .load_tool_output_artifact("out-1234abcd")
            .expect("读取工具输出工件失败")
            .expect("工件应存在");
        assert_eq!(loaded.0, "remote_exec");
        assert_eq!(loaded.1, "完整输出");
        assert!(
            store
                .save_tool_output_artifact("../escape", "x", "y")
                .is_err()
        );
        assert_eq!(
            store
                .load_tool_output_artifact("out-missing")
                .expect("不存在应返回 None"),
            None
        );
    }
}
