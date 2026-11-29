//! SQLite 领域仓储实现集合与冷启动旧文件迁移入口。

mod catalog;
mod history;
mod known_hosts;
mod legacy_migrate;
mod projects;
mod settings;
mod sync_history;
mod sync_state;

pub use catalog::SqliteSessionStore;
pub use history::SqliteHistoryStore;
pub use known_hosts::SqliteKnownHostsStore;
pub(crate) use legacy_migrate::migrate_legacy_files_if_needed;
pub use projects::{SqliteApiProjectStore, SqliteGitProjectStore};
pub use settings::SqliteSettingsStore;
pub use sync_history::SqliteSyncHistoryStore;
pub use sync_state::{
    ChangeLogRecord, DEFAULT_TOMBSTONE_RETENTION_MS, GcReport, SqliteSyncStateStore,
    SyncConflictInput, SyncConflictRecord, SyncMetaRecord, SyncStateRepository,
};
