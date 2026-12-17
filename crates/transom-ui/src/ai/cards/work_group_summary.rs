//! AI 工作组摘要文案生成与分组单元测试。

use transom_ui_icons::{AppIcon, DomainIcon, UiIcon};

use crate::app::ai::state::UiChatItem;

/// 聚合后的工作组实时执行统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app::ai) struct WorkGroupStats {
    pub(in crate::app::ai) total: usize,
    pub(in crate::app::ai) running: usize,
    pub(in crate::app::ai) succeeded: usize,
    pub(in crate::app::ai) failed: usize,
    pub(in crate::app::ai) duration_ms: u64,
}

/// 统计工作组内工具调用的总数、运行中、成功、失败数量与累计耗时。
pub(in crate::app::ai) fn summarize_work_group_stats(items: &[UiChatItem]) -> WorkGroupStats {
    let mut stats = WorkGroupStats::default();
    for item in items {
        if let UiChatItem::ToolCard {
            running,
            ok,
            duration_ms,
            ..
        } = item
        {
            stats.total = stats.total.saturating_add(1);
            if *running {
                stats.running = stats.running.saturating_add(1);
            } else if *ok {
                stats.succeeded = stats.succeeded.saturating_add(1);
            } else {
                stats.failed = stats.failed.saturating_add(1);
            }
            stats.duration_ms = stats.duration_ms.saturating_add(*duration_ms);
        }
    }
    stats
}

pub(in crate::app::ai) fn summarize_work_group_compact(items: &[UiChatItem]) -> String {
    let mut cmd_count = 0usize;
    let mut file_count = 0usize;
    let mut sub_count = 0usize;
    let mut hosts: Vec<&str> = Vec::new();

    for item in items {
        if let UiChatItem::ToolCard {
            tool_name,
            host_label,
            ..
        } = item
        {
            match tool_name.as_str() {
                "remote_exec" | "remote_exec_bulk" | "container_ops" => cmd_count += 1,
                "remote_fs" | "transfer_file" | "read_output" => file_count += 1,
                "delegate_task" => sub_count += 1,
                _ => {}
            }
            let h = host_label.trim();
            if !h.is_empty()
                && h != rust_i18n::t!("ai.scope_global_label").as_ref()
                && !hosts.contains(&h)
            {
                hosts.push(h);
            }
        }
    }

    let mut parts = Vec::new();
    if file_count > 0 {
        parts.push(rust_i18n::t!("ai.wg_file_ops", count = file_count).to_string());
    }
    if cmd_count > 0 {
        parts.push(rust_i18n::t!("ai.wg_cmd_ops", count = cmd_count).to_string());
    }
    if sub_count > 0 {
        parts.push(rust_i18n::t!("ai.wg_subtasks", count = sub_count).to_string());
    }
    if !hosts.is_empty() {
        let host_text = if hosts.len() <= 2 {
            hosts.join(", ")
        } else {
            rust_i18n::t!(
                "ai.wg_hosts_more",
                h1 = hosts[0],
                h2 = hosts[1],
                total = hosts.len()
            )
            .to_string()
        };
        parts.push(host_text);
    }
    parts.join(" · ")
}

pub(in crate::app::ai) fn summarize_tool_activity(
    items: &[UiChatItem],
) -> Option<(AppIcon, String)> {
    let mut has_cmd = false;
    let mut has_file = false;
    for item in items {
        if let UiChatItem::ToolCard { tool_name, .. } = item {
            match tool_name.as_str() {
                "remote_exec" | "remote_exec_bulk" | "container_ops" => has_cmd = true,
                "remote_fs" | "transfer_file" | "read_output" => has_file = true,
                _ => {}
            }
        }
    }
    match (has_file, has_cmd) {
        (true, true) => Some((
            AppIcon::Ui(UiIcon::LIST_FILES),
            rust_i18n::t!("ai.wg_read_and_ran").to_string(),
        )),
        (true, false) => Some((
            AppIcon::Ui(UiIcon::LIST_FILES),
            rust_i18n::t!("ai.wg_read_files").to_string(),
        )),
        (false, true) => Some((
            AppIcon::Domain(DomainIcon::TERMINAL),
            rust_i18n::t!("ai.wg_ran_commands").to_string(),
        )),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{WorkGroupStats, summarize_work_group_stats};
    use crate::app::ai::state::UiChatItem;

    fn tool(running: bool, ok: bool, duration_ms: u64) -> UiChatItem {
        UiChatItem::ToolCard {
            id: "t".to_owned(),
            call_id: String::new(),
            goal_id: None,
            running,
            tool_name: "remote_exec".to_owned(),
            host_label: "web-01".to_owned(),
            risk_label: String::new(),
            summary: "uptime".to_owned(),
            output: String::new(),
            ok,
            duration_ms,
            diff_preview: None,
            revert_target_path: None,
            revert_backup_path: None,
        }
    }

    #[test]
    fn counts_running_success_and_failure_in_real_time() {
        let items = vec![
            tool(false, true, 120),
            tool(false, false, 80),
            tool(true, true, 0),
            UiChatItem::Reasoning {
                id: "r".to_owned(),
                text: "分析".to_owned(),
                streaming: false,
            },
        ];
        assert_eq!(
            summarize_work_group_stats(&items),
            WorkGroupStats {
                total: 3,
                running: 1,
                succeeded: 1,
                failed: 1,
                duration_ms: 200,
            }
        );
    }
}
