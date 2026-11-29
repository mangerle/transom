//! 会话录制与回放管理的数据模型与文件扫描工具。

use std::path::PathBuf;
use transom_core::TabId;
use transom_store::RecordingRepository;
use transom_terminal::parse_cast_file;

/// 录制元数据条目。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RecordingEntry {
    pub file_name: String,
    pub path: PathBuf,
    pub title: String,
    pub width: u16,
    pub height: u16,
    pub duration_secs: f64,
    pub step_count: usize,
    pub modified_display: String,
}

/// 回放管理弹窗状态。
pub(crate) struct ReplayModalState {
    pub target_tab_id: TabId,
    pub entries: Vec<RecordingEntry>,
    pub selected_index: usize,
}

/// 扫描录制仓储下全部 `.cast` 脚本并解析头部摘要。
pub(crate) fn scan_recordings(recording_assets: &dyn RecordingRepository) -> Vec<RecordingEntry> {
    let mut entries = Vec::new();
    for item in recording_assets.list_recordings() {
        let Ok((header, events)) = parse_cast_file(&item.path) else {
            continue;
        };

        let duration = events.last().map_or(0.0, |e| e.time);
        let step_count = events
            .iter()
            .filter(|e| e.event_type == transom_terminal::CastEventType::Input)
            .count();

        entries.push(RecordingEntry {
            file_name: item.file_name,
            path: item.path,
            title: header.title.unwrap_or_default(),
            width: header.width,
            height: header.height,
            duration_secs: duration,
            step_count,
            modified_display: item.modified_display,
        });
    }

    entries.sort_by(|a, b| b.file_name.cmp(&a.file_name));
    entries
}
