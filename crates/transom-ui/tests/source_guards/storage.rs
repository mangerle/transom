//! 存储收口与边界防回退守卫：确保 UI 与应用层不绕过 `StorageService` 直接拼内部路径或构造 Store。

use crate::common::{normalized_path, walkdir_like};
use std::path::Path;

fn production_code_before_tests(content: &str) -> &str {
    content
        .split("\n#[cfg(test)]")
        .next()
        .unwrap_or(content)
}

#[test]
fn ui_does_not_bypass_storage_service_with_platform_internal_dirs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let forbidden = [
        "paths::config_dir(",
        "paths::themes_dir(",
        "paths::compose_dir(",
        "paths::recordings_dir(",
        "paths::audit_dir(",
        "paths::log_dir(",
        "paths::log_file_path(",
    ];
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("crates/transom-ui/src")) {
        let path = normalized_path(&entry);
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs")
            || path.ends_with("/tests.rs")
        {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        let prod = production_code_before_tests(&content);
        for (index, line) in prod.lines().enumerate() {
            if forbidden.iter().any(|pat| line.contains(pat)) {
                offenders.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "UI 生产代码禁止直接读取内部存储目录，请通过 StorageService / UiServices 注入:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn app_and_ui_do_not_construct_stores_or_leak_ai_store_paths() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let forbidden = [
        "AiStore::new(",
        "AiStore::with_root(",
        "JsonSessionStore::new(",
        "JsonSettingsStore::new(",
        "JsonKnownHostsStore::new(",
        "JsonHistoryStore::new(",
        "JsonGitProjectStore::new(",
        "JsonApiProjectStore::new(",
        ".custom_skills_dir(",
        ".checkpoint_blobs_dir(",
    ];
    let mut offenders = Vec::new();
    for base in ["apps/transom/src", "crates/transom-ui/src"] {
        for entry in walkdir_like(&root.join(base)) {
            let path = normalized_path(&entry);
            if entry.extension().and_then(|ext| ext.to_str()) != Some("rs")
                || path.ends_with("/tests.rs")
            {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&entry) else {
                continue;
            };
            let prod = production_code_before_tests(&content);
            for (index, line) in prod.lines().enumerate() {
                if forbidden.iter().any(|pat| line.contains(pat)) {
                    offenders.push(format!("{path}:{}: {}", index + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "应用层与 UI 层禁止绕过 StorageService 构造 Store 或访问 AiStore 内部路径:\n{}",
        offenders.join("\n")
    );
}
