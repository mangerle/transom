//! SQLite 领域仓储实现集合。

mod catalog;
mod history;
mod known_hosts;
mod projects;
mod settings;
mod sync_helpers;
mod sync_history;
mod sync_state;

pub use catalog::SqliteSessionStore;
pub use history::SqliteHistoryStore;
pub use known_hosts::SqliteKnownHostsStore;
pub use projects::{SqliteApiProjectStore, SqliteGitProjectStore};
pub use settings::SqliteSettingsStore;
pub use sync_history::SqliteSyncHistoryStore;
pub use sync_state::{
    CATALOG_SYNC_ENTITY_TYPES, ChangeLogRecord, DEFAULT_TOMBSTONE_RETENTION_MS, GcReport,
    SqliteSyncStateStore, SyncConflictInput, SyncConflictRecord, SyncMetaRecord,
    SyncStateRepository,
};
