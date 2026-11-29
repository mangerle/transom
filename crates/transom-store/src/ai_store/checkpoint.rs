//! AI 检查点清单的持久化、并发保护与原子写入。
//!
//! 设计原理（Why）：
//! - 检查点决定文件能否安全回滚，必须使用与其它私有配置一致的原子写入，不能直接覆盖；
//! - 读改写流程由 `checkpoint_lock` 串行化，避免多个工具同时备份文件时互相覆盖记录；
//! - 清单读取设置体积上限，防止损坏或恶意膨胀文件拖垮主流程。

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use transom_ai_contracts::{AiError, CheckpointManifest, FileBackupRecord};
use transom_core::{AppError, ErrorCode};

use super::{AiStore, resolve_id_file_path};
use crate::file_io::write_atomic;

/// 单个对话检查点清单允许的最大体积。
pub const MAX_CHECKPOINT_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

impl AiStore {
    /// 返回检查点快照二进制/文本文件的受控存储目录（仅存储层内部使用）。
    fn checkpoint_blobs_dir(&self) -> PathBuf {
        self.root.join("checkpoints").join("blobs")
    }

    /// 将快照字节内容安全写入检查点快照目录，并返回保存路径。
    pub fn save_checkpoint_blob_bytes(&self, blob_id: &str, bytes: &[u8]) -> Result<String, AiError> {
        let blob_dir = self.checkpoint_blobs_dir();
        let path = resolve_id_file_path(&blob_dir, blob_id, "bak")?;
        write_atomic(&path, bytes).map_err(|err| map_storage_error(&path, err))?;
        Ok(path.display().to_string())
    }

    /// 将本地文件复制到检查点快照目录，并返回保存路径。
    pub fn copy_checkpoint_blob_from(&self, blob_id: &str, src: &Path) -> Result<String, AiError> {
        let blob_dir = self.checkpoint_blobs_dir();
        let path = resolve_id_file_path(&blob_dir, blob_id, "bak")?;
        fs::create_dir_all(&blob_dir).map_err(|err| AiError::StorageFailed {
            target: blob_dir.display().to_string(),
            reason: err.to_string(),
        })?;
        fs::copy(src, &path).map_err(|err| AiError::StorageFailed {
            target: path.display().to_string(),
            reason: err.to_string(),
        })?;
        Ok(path.display().to_string())
    }

    /// 在沙箱校验通过后读取检查点快照文本内容。
    pub fn read_checkpoint_blob(
        &self,
        backup_path: &str,
        max_bytes: usize,
    ) -> Result<String, AiError> {
        let allowed_root = self.checkpoint_blobs_dir();
        let canon_root = fs::canonicalize(&allowed_root).map_err(|_| AiError::StorageFailed {
            target: allowed_root.display().to_string(),
            reason: "快照目录不存在，无法还原".to_owned(),
        })?;
        let canon_file = fs::canonicalize(backup_path).map_err(|err| AiError::StorageFailed {
            target: backup_path.to_owned(),
            reason: format!("找不到备份快照文件（{backup_path}）: {err}"),
        })?;
        if !canon_file.starts_with(&canon_root) {
            return Err(AiError::StorageFailed {
                target: backup_path.to_owned(),
                reason: "拒绝访问受控快照目录之外的路径".to_owned(),
            });
        }
        let metadata = fs::metadata(&canon_file).map_err(|err| AiError::StorageFailed {
            target: backup_path.to_owned(),
            reason: err.to_string(),
        })?;
        if metadata.len() > max_bytes as u64 {
            return Err(AiError::StorageFailed {
                target: backup_path.to_owned(),
                reason: format!("备份快照体积超过上限（{} 字节）", max_bytes),
            });
        }
        fs::read_to_string(&canon_file).map_err(|err| AiError::StorageFailed {
            target: backup_path.to_owned(),
            reason: err.to_string(),
        })
    }

    /// 读取指定对话的检查点清单；文件不存在时返回空清单。
    pub fn load_checkpoint_manifest(
        &self,
        conversation_id: &str,
    ) -> Result<CheckpointManifest, AiError> {
        let _guard = self.checkpoint_lock.lock();
        self.load_checkpoint_manifest_unlocked(conversation_id)
    }

    /// 原子保存完整检查点清单。
    pub fn save_checkpoint_manifest(&self, manifest: &CheckpointManifest) -> Result<(), AiError> {
        let _guard = self.checkpoint_lock.lock();
        self.save_checkpoint_manifest_unlocked(manifest)
    }

    /// 在同一把锁内读取、追加单条备份记录并原子写回。
    pub fn append_checkpoint_record(
        &self,
        conversation_id: &str,
        entry_id: &str,
        record: FileBackupRecord,
    ) -> Result<(), AiError> {
        let _guard = self.checkpoint_lock.lock();
        let mut manifest = self.load_checkpoint_manifest_unlocked(conversation_id)?;
        manifest.record_backup(entry_id, record);
        self.save_checkpoint_manifest_unlocked(&manifest)
    }

    fn load_checkpoint_manifest_unlocked(
        &self,
        conversation_id: &str,
    ) -> Result<CheckpointManifest, AiError> {
        let raw: Option<String> = self
            .db
            .read(|conn| {
                conn.query_row(
                    "SELECT manifest_json FROM ai_checkpoints WHERE conversation_id = ?1",
                    [conversation_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| AppError::with_detail(ErrorCode::Io, err.to_string()))
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_checkpoints".to_owned(),
                reason: err.to_string(),
            })?;
        let Some(raw) = raw else {
            return Ok(CheckpointManifest {
                conversation_id: conversation_id.to_owned(),
                turns: Vec::new(),
            });
        };
        if raw.len() as u64 > MAX_CHECKPOINT_MANIFEST_BYTES {
            return Err(AiError::StorageFailed {
                target: "ai_checkpoints".to_owned(),
                reason: format!(
                    "检查点清单超过体积上限（实际 {} 字节，上限 {MAX_CHECKPOINT_MANIFEST_BYTES} 字节）",
                    raw.len()
                ),
            });
        }
        serde_json::from_str(&raw).map_err(|err| AiError::StorageFailed {
            target: "ai_checkpoints".to_owned(),
            reason: err.to_string(),
        })
    }

    fn save_checkpoint_manifest_unlocked(
        &self,
        manifest: &CheckpointManifest,
    ) -> Result<(), AiError> {
        let payload =
            serde_json::to_string(manifest).map_err(|err| AiError::StorageFailed {
                target: "ai_checkpoints".to_owned(),
                reason: err.to_string(),
            })?;
        self.db
            .write(|uow| {
                uow.execute(
                    "INSERT INTO ai_checkpoints (conversation_id, manifest_json, updated_at_ms)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(conversation_id) DO UPDATE SET
                       manifest_json = excluded.manifest_json,
                       updated_at_ms = excluded.updated_at_ms",
                    params![manifest.conversation_id, payload, uow.now_ms()],
                )
                .map_err(|err| AppError::with_detail(ErrorCode::Io, err.to_string()))?;
                Ok(())
            })
            .map_err(|err| AiError::StorageFailed {
                target: "ai_checkpoints".to_owned(),
                reason: err.to_string(),
            })
    }
}

fn map_storage_error(path: &Path, error: AppError) -> AiError {
    AiError::StorageFailed {
        target: path.display().to_string(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::AiStore;
    use transom_ai_contracts::{CheckpointManifest, FileBackupRecord};

    #[test]
    fn checkpoint_manifest_roundtrips_and_appends_in_one_transaction() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = AiStore::with_root(dir.path().to_path_buf());
        let record = FileBackupRecord {
            target: "local".to_owned(),
            path: "/tmp/app.conf".to_owned(),
            backup_path: Some("/tmp/app.conf.bak".to_owned()),
            existed_before: true,
        };
        store
            .append_checkpoint_record("conv-1", "turn-1", record.clone())
            .expect("追加检查点失败");
        store
            .append_checkpoint_record("conv-1", "turn-1", record.clone())
            .expect("追加第二条检查点失败");

        let manifest = store
            .load_checkpoint_manifest("conv-1")
            .expect("读取检查点失败");
        assert_eq!(manifest.turns.len(), 1);
        assert_eq!(manifest.turns[0].backups.len(), 2);

        let empty = CheckpointManifest {
            conversation_id: "conv-2".to_owned(),
            turns: Vec::new(),
        };
        store
            .save_checkpoint_manifest(&empty)
            .expect("保存空检查点失败");
        assert!(
            store
                .load_checkpoint_manifest("conv-2")
                .expect("读取空检查点失败")
                .turns
                .is_empty()
        );
    }
}
