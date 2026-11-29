//! 审计日志查看器数据模型与文件扫描工具。

use gpui_kit::Entity;
use gpui_kit::component::input::InputState;
use std::path::Path;
use transom_store::AuditRepository;

pub(crate) use transom_store::AuditLogRecord as AuditLogEntry;

/// 单次读取最大字节数（2 MiB），防止大文件撑爆 UI 线程。
pub(crate) const MAX_AUDIT_LOG_BYTES: usize = 2 * 1024 * 1024;

/// 审计日志查看器状态。
pub(crate) struct AuditViewer {
    pub target_title: String,
    pub session_name: Option<String>,
    pub host: Option<String>,
    pub entries: Vec<AuditLogEntry>,
    pub selected_index: usize,
    pub content: String,
    pub is_truncated: bool,
    pub search_input: Entity<InputState>,
    pub show_all: bool,
}

/// 扫描审计目录并按会话与过滤条件返回条目。
pub(crate) fn find_session_audit_logs(
    audit_assets: &dyn AuditRepository,
    session_name: Option<&str>,
    host: Option<&str>,
    show_all: bool,
) -> Vec<AuditLogEntry> {
    audit_assets.list_entries(session_name, host, show_all)
}

/// 从审计仓储流式读取纯文本并剥离 ANSI 转义字符。
pub(crate) fn read_log_content(
    audit_assets: &dyn AuditRepository,
    path: &Path,
    max_bytes: usize,
) -> (String, bool) {
    let Ok((buffer, is_truncated)) = audit_assets.read_raw_limited(path, max_bytes) else {
        return (rust_i18n::t!("audit_viewer.read_failed").to_string(), false);
    };
    let raw = String::from_utf8_lossy(&buffer);
    (strip_ansi_escapes(&raw), is_truncated)
}

/// 轻量级剥离终端 ANSI 转义字符序列并保留规整纯文本。
pub(crate) fn strip_ansi_escapes(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() || c == 'm' || c == 'K' || c == 'H' || c == 'J' {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                chars.next();
                for c in chars.by_ref() {
                    if c == '\x07' || c == '\x1b' {
                        break;
                    }
                }
            }
        } else if ch == '\r' {
            // 忽略回车符，保留换行
            if chars.peek() != Some(&'\n') {
                output.push('\n');
            }
        } else {
            output.push(ch);
        }
    }
    output
}

pub(crate) fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
