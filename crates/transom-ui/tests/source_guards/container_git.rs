//! 容器与 Git 实体边界、命令总线与迁移防回退守卫。

use crate::common::walkdir_like;
/// Git 进程级配置只能由控制平面写入：界面不得再直接调用 set_git_*。
#[test]
fn git_config_is_controller_owned() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for pattern in [
            "transom_git::set_git_program",
            "transom_git::set_git_author",
        ] {
            if content.contains(pattern) {
                offenders.push(format!("{}: {pattern}", entry.display()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "界面不得直接写 Git 全局配置，请投递 GitCommand::Configure：\n{}",
        offenders.join("\n")
    );
}
/// 会话、容器与 Git 的侧栏行必须复用同一套表现状态，列表留白也必须走同一入口。
#[test]
fn sidebars_share_row_presentation_and_list_frame() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for relative in [
        "src/sidebar/tree/session_row.rs",
    ] {
        let content = std::fs::read_to_string(root.join(relative)).expect("读取侧栏行失败");
        assert!(
            content.contains("sidebar_row_band") && content.contains("SidebarRowState"),
            "{relative} 必须使用共享 SidebarRowState 与 sidebar_row_band"
        );
        assert!(
            !content.contains("p.list_background"),
            "{relative} 不得重新维护普通行底色"
        );
    }
    for relative in [
        "src/sidebar/tree/folder_row.rs",
    ] {
        let content = std::fs::read_to_string(root.join(relative)).expect("读取侧栏分组行失败");
        assert!(
            content.contains("sidebar_group_row_band"),
            "{relative} 必须使用共享 sidebar_group_row_band"
        );
    }
    for relative in ["src/sidebar/mod.rs"] {
        let content = std::fs::read_to_string(root.join(relative)).expect("读取侧栏列表失败");
        assert!(
            content.contains("sidebar_list_frame"),
            "{relative} 必须使用共享 sidebar_list_frame"
        );
    }
}
/// Git 工作区主视图与子视图已完成向 `Entity<GitWorkspace>` 迁移，不得再依赖 `AppShell`。
#[test]
fn git_workspace_views_have_no_app_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for dir in [
        "src/git/log_view",
        "src/git/diff_view",
        "src/git/commit_page",
        "src/git/commit_modal",
        "src/git/conflict_modal",
        "src/git/push_modal",
        "src/git/shelf",
        "src/git/sidebar",
    ] {
        for entry in walkdir_like(&root.join(dir)) {
            if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&entry) else {
                continue;
            };
            if content.contains("AppShell") {
                offenders.push(entry.display().to_string());
            }
        }
    }
    for file in [
        "src/git/stash.rs",
        "src/git/rebase_modal.rs",
        "src/git/workspace.rs",
        "src/git/bottom_log.rs",
    ] {
        let path = root.join(file);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if content.contains("AppShell") {
            offenders.push(file.to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "以下 Git 工作区视图文件仍包含 AppShell 耦合：\n{}",
        offenders.join("\n")
    );
}

/// Git 工作区实体级动作（提交、差异、日志、引用、工作树等）禁止再依赖 `AppShell`。
#[test]
fn git_workspace_actions_have_no_app_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for dir in ["src/git/actions/log_actions"] {
        for entry in walkdir_like(&root.join(dir)) {
            if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&entry) else {
                continue;
            };
            if content.contains("AppShell") {
                offenders.push(entry.display().to_string());
            }
        }
    }
    for file in [
        "src/git/actions/commit_actions.rs",
        "src/git/actions/diff_actions.rs",
        "src/git/actions/diff_nav.rs",
        "src/git/actions/diff_search.rs",
        "src/git/actions/workspace_refs.rs",
        "src/git/actions/shelf_actions.rs",
        "src/git/actions/ref_actions.rs",
    ] {
        let path = root.join(file);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if content.contains("AppShell") {
            offenders.push(file.to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "以下 Git 工作区动作文件仍包含 AppShell 耦合：\n{}",
        offenders.join("\n")
    );
}
/// Git 目录选择器、分组字段与项目/克隆独立弹窗实体禁止在代码中依赖 `AppShell`。
#[test]
fn git_modals_and_browser_have_no_app_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/git/dir_browser")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        if content
            .lines()
            .any(|line| !line.trim_start().starts_with("//") && line.contains("AppShell"))
        {
            offenders.push(entry.display().to_string());
        }
    }
    for file in [
        "src/git/form.rs",
        "src/git/folder_field.rs",
        "src/git/project_modal.rs",
        "src/git/clone_modal/mod.rs",
        "src/git/clone_modal/view.rs",
        "src/session_appearance.rs",
    ] {
        let path = root.join(file);
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if content
            .lines()
            .any(|line| !line.trim_start().starts_with("//") && line.contains("AppShell"))
        {
            offenders.push(file.to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "以下 Git 弹窗与浏览组件仍在代码中包含 AppShell 耦合：\n{}",
        offenders.join("\n")
    );
}
/// Git 模块不得再以 `shell` 类型的参数接收外壳：领域逻辑只借应用状态，
/// 需要窗口或跨标签的动作经 `WindowRequest` 队列交给外壳。
#[test]
fn git_modules_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/git")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "Git 模块不得再接收外壳参数，改为 &mut AppState 并经 WindowRequest 处理窗口动作: {offenders:?}"
    );
}

/// 弹窗宿主不得以 `shell` 类型的参数接收外壳：判定、提交、取消与渲染只借
/// 应用状态；设置保存等动作已下沉到 `impl AppState`。
#[test]
fn dialog_host_modules_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/dialog_host")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "弹窗宿主不得再接收外壳参数，改为 &mut AppState: {offenders:?}"
    );
}

/// 连接模块不得以 `shell` 类型的参数接收外壳：连接建立、本地终端启动、
/// 凭据事件与 Shell 菜单只借应用状态，标签创建与命令投递都在 `AppState`。
#[test]
fn connection_modules_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/connection")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "连接模块不得再接收外壳参数，改为 &mut AppState: {offenders:?}"
    );
}

/// 分屏模块不得以 `shell` 类型的参数接收外壳：并排状态增删查改只借应用状态，
/// 激活与关闭动作经 `WindowRequest` 在渲染期执行。
#[test]
fn tiling_modules_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/tiling")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "分屏模块不得再接收外壳参数，改为 &mut AppState: {offenders:?}"
    );
}

/// 录制模块不得以 `shell` 类型的参数接收外壳：录制启停、回放弹窗与播放器
/// 启动只借应用状态，激活标签经 `WindowRequest` 排期。
#[test]
fn record_modules_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src/record")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{}:{}", entry.display(), index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "录制模块不得再接收外壳参数，改为 &mut AppState: {offenders:?}"
    );
}

/// 面板与设置类模块不得以 `shell` 类型的参数接收外壳：这些动作只改应用，
/// 窗口级副作用已统一走 `WindowRequest`。
#[test]
fn panels_take_app_state_not_shell() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for dir in [
        "src/forward",
        "src/settings",
        "src/snippets",
        "src/batch",
        "src/audit_viewer",
        "src/monitor",
        "src/keys",
        "src/status_bar",
    ] {
        for entry in walkdir_like(&root.join(dir)) {
            if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&entry) else {
                continue;
            };
            for (index, line) in content.lines().enumerate() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("//") {
                    continue;
                }
                if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                    offenders.push(format!("{}:{}", entry.display(), index + 1));
                }
            }
        }
    }
    for file in ["src/shortcuts.rs", "src/zmodem.rs"] {
        let Ok(content) = std::fs::read_to_string(root.join(file)) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                offenders.push(format!("{file}:{}", index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "这些模块不得再接收外壳参数，改为 &mut AppState: {offenders:?}"
    );
}

/// 编辑器关闭续行的决策必须留在实体侧：桥接只借工作区快照、脏标签集合，
/// 不再在桥接里解析标签组。
#[test]
fn editor_close_resolution_lives_on_entity() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let close = std::fs::read_to_string(root.join("src/editor/close.rs"))
        .expect("读取 editor/close.rs 失败");
    assert!(
        close.contains("fn finish_close_intent") && close.contains("fn tabs_for_pending_close"),
        "关闭续行决策必须由 EditorPanels 自行完成（finish_close_intent / tabs_for_pending_close）"
    );
    let bridge = std::fs::read_to_string(root.join("src/editor/bridge/lifecycle.rs"))
        .expect("读取 editor/bridge/lifecycle.rs 失败");
    assert!(
        !bridge.contains("fn tabs_for_pending_close"),
        "标签解析不得回退到 editor/bridge/lifecycle.rs"
    );
}

/// 云同步事件结果必须由实体方法落地：调度节拍、冲突清理、历史与提示文案
/// 不得在 events 桥接里直接写 `view.state`。
#[test]
fn cloud_sync_events_use_entity_methods() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let entity = std::fs::read_to_string(root.join("src/cloud_sync/entity.rs"))
        .expect("读取 cloud_sync/entity.rs 失败");
    for method in [
        "fn mark_check_finished",
        "fn apply_push_success",
        "fn apply_pull_success",
        "fn set_message",
    ] {
        assert!(
            entity.contains(method),
            "云同步结果必须由实体落地：{method}"
        );
    }
    let bridge = std::fs::read_to_string(root.join("src/cloud_sync/events.rs"))
        .expect("读取 cloud_sync/events.rs 失败");
    assert!(
        !bridge.contains("view.state."),
        "cloud_sync/events.rs 不得直接写实体字段，应调用 CloudSyncView 方法"
    );
}

/// SFTP 输入提交的参数必须收敛为参数对象，避免平铺七个参数造成顺序错误。
#[test]
fn sftp_commit_uses_params_object() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let commit = std::fs::read_to_string(root.join("src/sftp/file_ops/commit.rs"))
        .expect("读取 sftp/file_ops/commit.rs 失败");
    assert!(
        commit.contains("params: SftpInputCommit<'_>") && commit.contains("struct SftpInputCommit"),
        "commit_sftp_input_value 必须使用 SftpInputCommit 参数对象"
    );
}

/// 禁止再新增"整状态上下文"（`{ state: &mut AppState }` 形式的马甲）。
///
/// 允许清单是迁移期债务：当前只剩 GitActions，修复后必须把清单清空，
/// 新出现的整状态上下文一律失败。
#[test]
fn whole_state_contexts_are_registered() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.starts_with("state:")
                && trimmed.contains("AppState")
                && trimmed.contains("&'a mut")
            {
                let relative = entry.strip_prefix(root.join("src")).unwrap_or(&entry);
                offenders.push(crate::common::normalized_path(relative));
            }
        }
    }
    offenders.sort();
    offenders.dedup();
    assert_eq!(
        offenders,
        Vec::<String>::new(),
        "不允许任何整状态上下文（`{{ state: &mut AppState }}`）复活"
    );
}

/// 全仓携壳参数只允许出现在窗口生命周期文件；其余模块必须清零。
#[test]
fn shell_parameters_are_registered() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        for line in content.lines() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("shell: &mut AppShell") || line.contains("shell: &AppShell") {
                let relative = entry.strip_prefix(root.join("src")).unwrap_or(&entry);
                offenders.push(crate::common::normalized_path(relative));
            }
        }
    }
    assert_eq!(
        offenders,
        vec!["window_state.rs".to_string(), "window_state.rs".to_string()],
        "携壳参数只允许留在窗口生命周期（保存窗口状态与关闭应用）"
    );
}

/// 超参热点必须使用参数对象：端口转发、SFTP 同步执行与回放播放器开场三处
/// 原先平铺 6–7 个参数，禁止回退。
#[test]
fn hotspot_functions_use_params_objects() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cases = [
        (
            "src/sftp/sync_actions.rs",
            "struct SftpSyncExecute",
            "params: SftpSyncExecute<'_>",
        ),
        (
            "src/record/ops.rs",
            "struct CastPlayerOpen",
            "params: CastPlayerOpen",
        ),
    ];
    for (file, marker, param) in cases {
        let content = std::fs::read_to_string(root.join(file)).expect("读取参数对象文件失败");
        assert!(content.contains(marker), "{file} 缺少参数对象：{marker}");
        assert!(
            content.contains(param),
            "{file} 函数未使用参数对象：{param}"
        );
    }
}

/// 生产源码单文件不得超过 500 行：超限必须按关注点拆分子模块。
#[test]
fn no_source_file_over_500_lines() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        let lines = content.lines().count();
        if lines > 500 {
            offenders.push(format!("{}: {lines}", entry.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "单文件超过 500 行必须拆分为子模块: {offenders:?}"
    );
}
/// SFTP 本地右键菜单必须按动作域拆分：主构造器只决定顺序与条件，
/// 单函数不超过 60 行。
#[test]
fn local_context_menu_is_split() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join("src/sftp/local_pane_view/context_menu.rs"))
        .expect("读取 sftp/local_pane_view/context_menu.rs 失败");
    for helper in [
        "fn build_parent_entry_menu",
        "fn append_edit_item",
        "fn append_create_items",
        "fn append_paste_item",
    ] {
        assert!(source.contains(helper), "右键菜单缺少拆分函数：{helper}");
    }
    let start = source
        .find("fn build_local_context_menu")
        .expect("缺少 build_local_context_menu");
    let brace = source[start..]
        .find('{')
        .map(|i| start + i)
        .expect("缺少函数体");
    let mut depth = 0i32;
    let mut end = None;
    for (offset, ch) in source[brace..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(brace + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let lines = source[start..end.expect("函数体未闭合")].lines().count();
    assert!(lines <= 60, "build_local_context_menu 超过 60 行：{lines}");
}
/// 纵向标签行必须拆分：主函数只做快照、拖拽与事件装配，不超过 80 行。
#[test]
fn vertical_tab_row_is_split() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join("src/workspace/vertical_tabs/item.rs"))
        .expect("读取 workspace/vertical_tabs/item.rs 失败");
    for helper in [
        "fn collect_row_data",
        "fn build_tab_band",
        "fn tab_band_labels",
        "fn add_tab_band_badges",
        "fn apply_row_events",
    ] {
        assert!(source.contains(helper), "纵向标签行缺少拆分函数：{helper}");
    }
    let start = source
        .find("fn render_vertical_tab_row")
        .expect("缺少 render_vertical_tab_row");
    let brace = source[start..]
        .find('{')
        .map(|i| start + i)
        .expect("缺少函数体");
    let mut depth = 0i32;
    let mut end = None;
    for (offset, ch) in source[brace..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(brace + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let lines = source[start..end.expect("函数体未闭合")].lines().count();
    assert!(lines <= 80, "render_vertical_tab_row 超过 80 行：{lines}");
}
/// 小于 30 行的源码文件只能是模块索引、共享导入或测试模块；
/// 新出现的单函数碎片文件一律视为碎片化回退。
#[test]
fn tiny_source_files_are_index_or_tests() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir_like(&root.join("src")) {
        if entry.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&entry) else {
            continue;
        };
        if content.lines().count() >= 30 {
            continue;
        }
        let name = entry
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !matches!(name, "mod.rs" | "common.rs" | "tests.rs") {
            offenders.push(format!("{}", entry.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "小于 30 行的文件只允许 mod.rs/common.rs/tests.rs: {offenders:?}"
    );
}
/// SFTP 本地工具栏动作行必须拆分：主函数只组合快捷目录与各动作组。
#[test]
fn local_actions_row_is_split() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let source = std::fs::read_to_string(root.join("src/sftp/local_pane_view/toolbar.rs"))
        .expect("读取 sftp/local_pane_view/toolbar.rs 失败");
    for helper in [
        "fn local_quick_paths",
        "fn local_transfer_buttons",
        "fn local_create_buttons",
        "fn local_file_edit_buttons",
        "fn local_view_toggles",
    ] {
        assert!(source.contains(helper), "本地工具栏缺少拆分函数：{helper}");
    }
    let start = source
        .find("fn render_local_actions_row")
        .expect("缺少 render_local_actions_row");
    let brace = source[start..]
        .find('{')
        .map(|i| start + i)
        .expect("缺少函数体");
    let mut depth = 0i32;
    let mut end = None;
    for (offset, ch) in source[brace..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(brace + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let lines = source[start..end.expect("函数体未闭合")].lines().count();
    assert!(lines <= 80, "render_local_actions_row 超过 80 行：{lines}");
}
/// SFTP 渲染与动作辅助不得平铺 6 个参数：必须使用参数对象。
#[test]
fn sftp_helpers_use_params_objects() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cases = [
        (
            "src/sftp/search_modal.rs",
            "struct SearchResultRow",
            "fn search_result_row(\n    row: SearchResultRow<'_>",
        ),
        (
            "src/sftp/queue_view/row.rs",
            "struct QueueActionSpec<F>",
            "fn queue_action_btn<F>(spec: QueueActionSpec<F>, cx: &mut Context<SftpPanelView>)",
        ),
        (
            "src/sftp/task.rs",
            "pub struct RemoteCopyRequest",
            "pub fn new_remote_copy(request: RemoteCopyRequest)",
        ),
        (
            "src/sftp/file_ops/commit.rs",
            "struct NewRemoteFileParams",
            "params: NewRemoteFileParams<'_>",
        ),
        (
            "src/sftp/remote_content/context_menu/transfer.rs",
            "struct ArchiveFormatItem",
            "fn append_archive_format_item(menu: PopupMenu, params: ArchiveFormatItem<'_>)",
        ),
    ];
    for (file, marker, param) in cases {
        // Windows 工作区可能将源码检出为 CRLF，多行模式匹配前统一规范化为 LF。
        let content = std::fs::read_to_string(root.join(file))
            .expect("读取 SFTP 参数对象文件失败")
            .replace("\r\n", "\n");
        assert!(content.contains(marker), "{file} 缺少参数对象：{marker}");
        assert!(
            content.contains(param),
            "{file} 函数未使用参数对象：{param}"
        );
    }
}
