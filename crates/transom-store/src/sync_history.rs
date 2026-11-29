//! 云同步历史：有界 JSON Lines 持久化与后台追加线程。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::thread::JoinHandle;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use transom_core::{SyncOperation, SyncTrigger};

use crate::write_atomic;

/// 历史文件读取与保留的上限。
pub const MAX_SYNC_HISTORY_ENTRIES: usize = 200;
/// 历史文件最大字节数；超过时按最近内容截断解析。
const MAX_HISTORY_BYTES: u64 = 512 * 1024;
/// 有界追加通道容量；历史不是关键事务，满载时丢弃新项并记录告警。
const HISTORY_QUEUE_CAPACITY: usize = 16;

/// 云同步历史条目状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncHistoryStatus {
    Idle,
    Success,
    Failed,
    Conflict,
    Running,
}

/// 可持久化的云同步活动记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncHistoryEntry {
    pub id: String,
    pub at_ms: i64,
    pub operation: SyncOperation,
    pub trigger: SyncTrigger,
    pub status: SyncHistoryStatus,
    pub provider: String,
    pub duration_ms: u64,
    pub sessions: usize,
    pub folders: usize,
    pub bytes: u64,
    pub message: String,
}

/// 云同步历史仓储抽象：支持多后端替换与测试 Mock。
pub trait SyncHistoryRepository: Send + Sync {
    /// 读取并解析最近的历史记录（按时间倒序）。
    fn load(&self) -> Vec<SyncHistoryEntry>;
    /// 异步入队追加一条历史记录。
    fn append(&self, entry: SyncHistoryEntry);
    /// 排空后台写队列并等待写线程安全退出。
    fn shutdown(&self);
}

/// 云同步历史存储实现：封装历史文件路径、读取与受控后台写线程。
#[derive(Debug)]
pub struct SyncHistoryStore {
    path: PathBuf,
    writer: Mutex<Option<SyncHistoryWriter>>,
}

impl SyncHistoryStore {
    /// 使用指定历史文件路径构造存储实例并启动后台写线程。
    pub fn new(path: PathBuf) -> Self {
        let writer = SyncHistoryWriter::spawn(path.clone());
        Self {
            path,
            writer: Mutex::new(writer),
        }
    }
}

impl SyncHistoryRepository for SyncHistoryStore {
    fn load(&self) -> Vec<SyncHistoryEntry> {
        load_history_from_path(&self.path)
    }

    fn append(&self, entry: SyncHistoryEntry) {
        if let Some(writer) = self.writer.lock().as_ref() {
            writer.append(entry);
        }
    }

    fn shutdown(&self) {
        let writer = self.writer.lock().take();
        drop(writer);
    }
}

impl Drop for SyncHistoryStore {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 追加线程命令。
enum HistoryCommand {
    Append(SyncHistoryEntry),
    Shutdown,
}

/// 有界异步历史写入器；Drop 时等待最后一次写入结束后退出。
#[derive(Debug)]
struct SyncHistoryWriter {
    tx: SyncSender<HistoryCommand>,
    handle: Option<JoinHandle<()>>,
}

impl SyncHistoryWriter {
    fn spawn(path: PathBuf) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel(HISTORY_QUEUE_CAPACITY);
        let handle = std::thread::Builder::new()
            .name("transom-sync-history".into())
            .spawn(move || {
                while let Ok(command) = rx.recv() {
                    match command {
                        HistoryCommand::Append(entry) => {
                            if let Err(error) = append_history(&path, entry) {
                                log::warn!(
                                    "写入云同步历史失败，路径: {}，原因: {}",
                                    path.display(),
                                    error
                                );
                            }
                        }
                        HistoryCommand::Shutdown => break,
                    }
                }
            })
            .map_err(|error| log::error!("启动云同步历史写线程失败，原因: {error}"))
            .ok()?;
        Some(Self {
            tx,
            handle: Some(handle),
        })
    }

    fn append(&self, entry: SyncHistoryEntry) {
        if self.tx.try_send(HistoryCommand::Append(entry)).is_err() {
            log::warn!("云同步历史队列已满，本次活动仅保留在内存中");
        }
    }
}

impl Drop for SyncHistoryWriter {
    fn drop(&mut self) {
        let _ = self.tx.send(HistoryCommand::Shutdown);
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            log::error!("云同步历史写线程异常退出");
        }
    }
}

fn load_history_from_path(path: &Path) -> Vec<SyncHistoryEntry> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::warn!(
                "读取云同步历史失败，路径: {}，原因: {}",
                path.display(),
                error
            );
            return Vec::new();
        }
    };
    let bytes = if bytes.len() as u64 > MAX_HISTORY_BYTES {
        &bytes[bytes.len() - MAX_HISTORY_BYTES as usize..]
    } else {
        &bytes[..]
    };
    let mut entries = Vec::with_capacity(64);
    for line in String::from_utf8_lossy(bytes).lines() {
        let Ok(entry) = serde_json::from_str::<SyncHistoryEntry>(line) else {
            continue;
        };
        entries.push(entry);
        if entries.len() > MAX_SYNC_HISTORY_ENTRIES {
            let excess = entries.len() - MAX_SYNC_HISTORY_ENTRIES;
            entries.drain(0..excess);
        }
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.at_ms));
    entries
}

fn append_history(path: &Path, entry: SyncHistoryEntry) -> std::io::Result<()> {
    let mut entries = load_history_from_path(path);
    entries.insert(0, entry);
    entries.sort_by_key(|item| std::cmp::Reverse(item.at_ms));
    entries.truncate(MAX_SYNC_HISTORY_ENTRIES);
    let mut content = String::with_capacity(entries.len().saturating_mul(512));
    for entry in entries {
        match serde_json::to_string(&entry) {
            Ok(line) => {
                content.push_str(&line);
                content.push('\n');
            }
            Err(error) => log::warn!("序列化云同步历史失败，已跳过该条记录: {error}"),
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_atomic(path, content.as_bytes()).map_err(|error| std::io::Error::other(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at_ms: i64, status: SyncHistoryStatus) -> SyncHistoryEntry {
        SyncHistoryEntry {
            id: format!("entry-{at_ms}"),
            at_ms,
            operation: SyncOperation::Check,
            trigger: SyncTrigger::Periodic,
            status,
            provider: "webdav".into(),
            duration_ms: 12,
            sessions: 3,
            folders: 1,
            bytes: 99,
            message: "测试记录".into(),
        }
    }

    #[test]
    fn history_load_sorts_and_limits_entries() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("history.jsonl");
        for index in 0..(MAX_SYNC_HISTORY_ENTRIES + 5) {
            append_history(&path, entry(index as i64, SyncHistoryStatus::Success))
                .expect("追加测试记录失败");
        }
        let store = SyncHistoryStore::new(path);
        let loaded = store.load();
        assert_eq!(loaded.len(), MAX_SYNC_HISTORY_ENTRIES);
        assert_eq!(loaded[0].at_ms, (MAX_SYNC_HISTORY_ENTRIES + 4) as i64);
    }

    #[test]
    fn invalid_lines_are_ignored_and_missing_file_is_empty() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("history.jsonl");
        let store = SyncHistoryStore::new(path.clone());
        assert!(store.load().is_empty());
        std::fs::write(&path, "not-json\n").expect("写入测试文件失败");
        assert!(store.load().is_empty());
    }

    #[test]
    fn store_shutdown_flushes_pending_entries() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("history.jsonl");
        let store = SyncHistoryStore::new(path);
        store.append(entry(1, SyncHistoryStatus::Conflict));
        store.shutdown();
        let loaded = store.load();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].status, SyncHistoryStatus::Conflict);
    }
}
