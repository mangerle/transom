//! 全工作区源码结构与异步任务生命周期守卫。

use crate::common::{impl_blocks, normalized_path, walkdir_like};
use crate::i18n::blank_test_modules;
use std::path::Path;

/// 粗略提取具名函数体并统计物理行数。
fn function_line_count(source: &str, name: &str) -> Option<usize> {
    let marker = format!("fn {name}(");
    let start = source.find(&marker)?;
    let open = source[start..].find('{')? + start;
    let mut depth = 0usize;
    for (offset, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(source[start..open + offset + 1].lines().count());
                }
            }
            _ => {}
        }
    }
    None
}

/// 工作区生产源码：只扫描 `apps/*/src` 与 `crates/*/src`。
fn workspace_source_files() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut out = Vec::new();
    for base in ["apps", "crates"] {
        for entry in walkdir_like(&root.join(base)) {
            let path = normalized_path(&entry);
            if !path.contains("/src/") || !path.ends_with(".rs") {
                continue;
            }
            if path.ends_with("/tests.rs")
                || path.ends_with("_tests.rs")
                || path.contains("/tests/")
            {
                continue;
            }
            if let Ok(content) = std::fs::read_to_string(&entry) {
                out.push((path, content));
            }
        }
    }
    out
}

/// 生产区域不得超过 500 个非空行，包含测试的物理文件不得超过 800 行。
#[test]
fn workspace_sources_respect_line_limits() {
    let mut offenders = Vec::new();
    for (path, content) in workspace_source_files() {
        let production_lines = blank_test_modules(&content)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
        let total_lines = content.lines().count();
        if production_lines > 500 || total_lines > 800 {
            offenders.push(format!(
                "{path}: 生产非空 {production_lines} 行，总计 {total_lines} 行"
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "生产区域超过 500 个非空行或总文件超过 800 行，必须先按关注点拆分：\n{}",
        offenders.join("\n")
    );
}

/// `Drop` 实现不得派生异步任务；同步析构必须登记资源并交给显式收尾路径。
#[test]
fn drop_impls_do_not_spawn_tasks() {
    let mut offenders = Vec::new();
    for (path, content) in workspace_source_files() {
        let production = blank_test_modules(&content);
        for body in impl_blocks(&production, "impl Drop for") {
            if body.contains("tokio::spawn") || body.contains("tokio::task::spawn") {
                offenders.push(path.clone());
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "以下 Drop 实现派生了异步任务，必须改为可追踪的显式清理队列：{offenders:?}"
    );
}

/// 生产代码不得用 `let _ = tokio::spawn(...)` 丢弃任务句柄。
#[test]
fn production_code_does_not_discard_spawn_handles() {
    let mut offenders = Vec::new();
    for (path, content) in workspace_source_files() {
        let production = blank_test_modules(&content);
        for (index, line) in production.lines().enumerate() {
            let line = line.trim();
            if line.contains("let _ = tokio::spawn(")
                || line.contains("let _ = tokio::task::spawn(")
            {
                offenders.push(format!("{path}:{}: {line}", index + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "生产代码不得丢弃异步任务句柄：\n{}",
        offenders.join("\n")
    );
}

/// 控制器主循环必须轮询所有常驻任务集合，避免已完成任务长期滞留。
#[test]
fn controller_polls_all_background_task_sets() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let content = std::fs::read_to_string(root.join("apps/transom/src/controller/mod.rs"))
        .expect("读取控制器主循环失败");
    for set in ["cleanup_set", "git_set"] {
        assert!(
            content.contains(&format!("state.{set}.join_next()")),
            "控制器主循环必须轮询 {set}，及时回收已完成任务并观察 panic"
        );
    }
    assert!(
        content.contains("state.sync_task.as_mut()"),
        "控制器主循环必须轮询云同步任务，完成或 panic 后清理任务句柄"
    );
}

/// 终端阻塞读写线程必须有拥有型句柄，并通过有界回收器统一 join。
#[test]
fn terminal_io_threads_are_reaped() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tasks = std::fs::read_to_string(root.join("crates/transom-terminal/src/view/tasks.rs"))
        .expect("读取终端 I/O 任务失败");
    let view = std::fs::read_to_string(root.join("crates/transom-terminal/src/view/mod.rs"))
        .expect("读取终端视图失败");
    assert!(
        tasks.contains("struct TerminalIoThreads")
            && tasks.contains("TERMINAL_THREAD_QUEUE_CAPACITY")
            && tasks.contains("reap_io_threads"),
        "终端读写线程必须由 TerminalIoThreads 持有并交给有界回收器"
    );
    assert!(
        view.contains("_reader_thread: Option<JoinHandle<()>>")
            && view.contains("_writer_thread: Option<JoinHandle<()>>"),
        "TerminalView 必须持有读写线程句柄"
    );
    let drop_impl = view
        .find("impl Drop for TerminalView")
        .map(|start| &view[start..])
        .expect("缺少 TerminalView Drop");
    assert!(
        drop_impl.contains("reap_io_threads"),
        "TerminalView 销毁时必须把读写线程交给回收器"
    );
}

/// UI 阻塞 IO 必须使用进程级固定线程池与有界队列，禁止每次调用裸建线程。
#[test]
fn blocking_io_pool_is_bounded() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let runtime = std::fs::read_to_string(root.join("crates/transom-ui/src/app/runtime.rs"))
        .expect("读取 UI 阻塞 IO 调度失败");
    for required in [
        "OnceLock",
        "BLOCKING_QUEUE_CAPACITY",
        "MAX_BLOCKING_WORKERS",
        "send_async",
    ] {
        assert!(
            runtime.contains(required),
            "UI 阻塞 IO 调度缺少固定线程池约束: {required}"
        );
    }
}

/// WebSocket 日志必须使用有界虚拟列表，禁止回退到全量字符串重建。
#[test]
fn websocket_log_uses_bounded_virtual_list() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let log = std::fs::read_to_string(
        root.join("crates/transom-ui/src/api_client/workspace/ws_log_view.rs"),
    )
    .expect("读取 WebSocket 日志视图失败");
    for required in [
        "MAX_WS_LOG_LINES",
        "MAX_WS_LOG_BYTES",
        "v_virtual_list",
        "scroll_to_item",
    ] {
        assert!(
            log.contains(required),
            "WebSocket 日志视图缺少有界虚拟列表约束: {required}"
        );
    }
}

/// SFTP 本地预览与属性读取必须走阻塞 IO 池，避免卡住 UI 线程。
#[test]
fn sftp_local_metadata_uses_blocking_pool() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for relative in [
        "crates/transom-ui/src/sftp/preview_actions.rs",
        "crates/transom-ui/src/sftp/properties.rs",
    ] {
        let content = std::fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("读取 {relative} 失败: {error}"));
        assert!(
            content.contains("spawn_blocking_local"),
            "SFTP 本地 IO 必须在阻塞池执行: {relative}"
        );
    }
}

/// Git 侧栏渲染只能读取实体缓存，禁止逐帧遍历项目并回查 Git 工作区。
#[test]
fn git_sidebar_render_uses_cached_badges() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let content = std::fs::read_to_string(root.join("crates/transom-ui/src/workspace/render.rs"))
        .expect("读取工作区渲染文件失败");
    assert!(
        !content.contains("git_workspace_of_project"),
        "Git 侧栏渲染不得逐帧回查工作区实体，分支应来自 GitHub.badges 缓存"
    );
    assert!(
        !content.contains("active_branches"),
        "Git 侧栏渲染不得每帧重建分支快照"
    );
}

/// 终端核心必须独立于 GPUI，视图 crate 只通过重导出使用核心能力。
#[test]
fn terminal_core_stays_gpui_free() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let core_manifest =
        std::fs::read_to_string(root.join("crates/transom-terminal-core/Cargo.toml"))
            .expect("读取终端核心清单失败");
    assert!(
        !core_manifest.contains("gpui"),
        "transom-terminal-core 不得依赖 GPUI，渲染适配应留在 transom-terminal"
    );
    for relative in [
        "crates/transom-terminal-core/src/engine/mod.rs",
        "crates/transom-terminal-core/src/input.rs",
        "crates/transom-terminal-core/src/osc/mod.rs",
        "crates/transom-terminal-core/src/record.rs",
        "crates/transom-terminal-core/src/search/mod.rs",
        "crates/transom-terminal-core/src/kitty_graphics/mod.rs",
    ] {
        assert!(
            root.join(relative).is_file(),
            "终端核心模块缺失: {relative}"
        );
    }
    let view_lib = std::fs::read_to_string(root.join("crates/transom-terminal/src/lib.rs"))
        .expect("读取终端视图入口失败");
    assert!(
        view_lib.contains("transom_terminal_core"),
        "终端视图必须通过 transom-terminal-core 复用核心逻辑"
    );
}

/// 领域错误必须使用 thiserror 枚举，并在跨层边界集中转换为 `AppError`。
/// 领域错误必须使用 thiserror 枚举，并在跨层边界集中转换为 `AppError`。
#[test]
fn domain_errors_are_typed_and_mapped() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (relative, name, consumer) in [
        (
            "crates/transom-net/src/sftp/error.rs",
            "SftpError",
            "crates/transom-net/src/sftp/ops.rs",
        ),
        (
            "crates/transom-net/src/forward/error.rs",
            "ForwardError",
            "crates/transom-net/src/forward/mod.rs",
        ),
        (
            "crates/transom-sync/src/error.rs",
            "SyncError",
            "crates/transom-sync/src/webdav/mod.rs",
        ),
        (
            "crates/transom-store/src/error.rs",
            "StorageError",
            "crates/transom-store/src/file_io.rs",
        ),
    ] {
        let source = std::fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("读取 {relative} 失败: {error}"));
        assert!(
            source.contains("#[derive(Debug, thiserror::Error)]"),
            "{name} 必须使用 thiserror 定义领域错误"
        );
        assert!(
            source.contains(&format!("impl From<{name}> for AppError")),
            "{name} 必须集中在模块边界转换为 AppError"
        );
        let consumer = std::fs::read_to_string(root.join(consumer))
            .unwrap_or_else(|error| panic!("读取 {consumer} 失败: {error}"));
        assert!(
            consumer.contains(&format!("{name}::")),
            "{consumer} 必须使用 {name}，不得继续用裸字符串构造领域错误"
        );
    }
}

/// 窗口请求队列必须声明容量上限并支持可覆盖请求合并。
#[test]
fn window_requests_are_bounded_and_coalesced() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let content =
        std::fs::read_to_string(root.join("crates/transom-ui/src/app/window_requests.rs"))
            .expect("读取窗口请求队列失败");
    for required in ["WINDOW_REQUEST_LIMIT", "is_coalescible", "retain("] {
        assert!(
            content.contains(required),
            "窗口请求队列缺少有界或合并约束: {required}"
        );
    }
}

/// 审计点名的长函数必须保持拆分后的规模，禁止重新长回单体函数。
#[test]
fn audit_hotspot_functions_stay_split() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (relative, function, limit) in [
        (
            "crates/transom-ui/src/forward/form.rs",
            "render_forward_add_form",
            120,
        ),
        (
            "crates/transom-ui/src/forward/row.rs",
            "render_forward_rule_row",
            80,
        ),
        (
            "crates/transom-ui/src/session_form/defaults.rs",
            "seed_from_init",
            110,
        ),
        (
            "crates/transom-ui/src/dialog_host/mod.rs",
            "render_body",
            60,
        ),
        (
            "crates/transom-ui/src/api_client/workspace/tree_view.rs",
            "render_tree",
            45,
        ),
        (
            "crates/transom-ui/src/app/container_requests.rs",
            "handle_container_request",
            50,
        ),
        (
            "crates/transom-ui/src/container/hub/dialog.rs",
            "render_hub_results_body",
            30,
        ),
        (
            "crates/transom-ui/src/git/commit_page/mod.rs",
            "render_git_commit_page",
            40,
        ),
        (
            "crates/transom-ui/src/container/detail/network.rs",
            "render_network_detail",
            50,
        ),
        (
            "crates/transom-ui/src/container/detail/files/mod.rs",
            "render_files",
            45,
        ),
        (
            "crates/transom-ui/src/git/actions/event_dispatch/action_done.rs",
            "handle_git_action_done",
            45,
        ),
        (
            "crates/transom-ui/src/container/pull_drawer.rs",
            "render_pull_task_card",
            50,
        ),
        (
            "crates/transom-ui/src/container/sidebar/empty.rs",
            "render_container_discovery",
            50,
        ),
        (
            "crates/transom-ui/src/container/stats/mod.rs",
            "render_container_stats",
            60,
        ),
        (
            "crates/transom-ui/src/session_form/serial.rs",
            "render_serial_fields",
            40,
        ),
        (
            "crates/transom-ui/src/session_form/ssh/mod.rs",
            "render_ssh_basic_fields",
            40,
        ),
        (
            "crates/transom-ui/src/sftp/sync_modal.rs",
            "sync_diff_list",
            40,
        ),
        (
            "crates/transom-ui/src/session_form/rdp.rs",
            "render_rdp_basic_fields",
            45,
        ),
        (
            "crates/transom-ui/src/container/detail/files/row.rs",
            "render_entry_row",
            35,
        ),
        (
            "crates/transom-ui/src/container/detail/raw_inspect.rs",
            "render_raw_inspect",
            35,
        ),
        (
            "crates/transom-ui/src/container/detail/overview.rs",
            "render_container_overview",
            35,
        ),
        (
            "crates/transom-ui/src/api_client/workspace/request_view.rs",
            "render_request_editor",
            35,
        ),
    ] {
        let source = std::fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("读取 {relative} 失败: {error}"));
        let lines = function_line_count(&source, function)
            .unwrap_or_else(|| panic!("{relative} 缺少函数 {function}"));
        assert!(
            lines <= limit,
            "{relative}::{function} 当前 {lines} 行，必须保持在 {limit} 行以内"
        );
    }
}

/// UI 搜索必须经过共享匹配器，禁止重新手写逐项小写副本。
#[test]
fn ui_search_uses_shared_matcher() {
    let mut offenders = Vec::new();
    for (path, content) in workspace_source_files() {
        if !path.contains("/crates/transom-ui/src/") || path.ends_with("/search.rs") {
            continue;
        }
        let production = blank_test_modules(&content);
        for (index, line) in production.lines().enumerate() {
            if line.contains(".to_lowercase().contains(")
                || line.contains(".to_ascii_lowercase().contains(")
            {
                offenders.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "UI 搜索必须复用 crate::search，不得逐项创建小写副本：\n{}",
        offenders.join("\n")
    );
}

/// 按钮链上不得再追加样式版 `hover`，返回违规行号。
///
/// 从 `.hover(|` 所在行向上回溯同一条语句：以 `;` 结尾或空行即视为跨过语句
/// 边界，遇到 `let` 声明则取该行作为链首。链首是 `Button::new` /
/// `IconButton::new` 即为违规。
fn style_hover_on_button_lines(source: &str) -> Vec<usize> {
    let lines: Vec<&str> = source.lines().collect();
    let mut hits = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.contains(".hover(|") {
            continue;
        }
        // 单行写法：构造与 hover 在同一行。
        if line.contains("Button::new(") || line.contains("IconButton::new(") {
            hits.push(index + 1);
            continue;
        }
        let mut cursor = index;
        let mut head = None;
        while cursor > 0 {
            cursor -= 1;
            let text = lines[cursor].trim();
            if text.is_empty() || text.ends_with(';') {
                break;
            }
            head = Some(cursor);
            if text.starts_with("let ") {
                break;
            }
        }
        let Some(head) = head else {
            continue;
        };
        let text = lines[head].trim();
        if text.contains("Button::new(") || text.contains("IconButton::new(") {
            hits.push(index + 1);
        }
    }
    hits
}

/// 按钮不得在同一条链上叠加样式版 hover。
///
/// 回归：`Button` 的 variant 自带 hover 样式（`self.hover_style`），
/// 调用方再用样式版 `.hover(..)` 会让 base 按钮的渲染路径设置两次 hover，
/// 命中 GPUI 的 `hover style already set` 断言，表现为启动即 panic。
#[test]
fn buttons_do_not_set_style_hover() {
    let mut offenders = Vec::new();
    for (path, content) in workspace_source_files() {
        if !path.contains("/crates/transom-ui/src/") {
            continue;
        }
        let production = blank_test_modules(&content);
        for line in style_hover_on_button_lines(&production) {
            offenders.push(format!("{path}:{line}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "按钮自带 hover 样式，不得再叠加样式版 .hover(..)；请把悬停底色挂到外层容器：\n{}",
        offenders.join("\n")
    );
}

/// 守卫自检：多行参数链与被外层容器接管的写法都必须判对，避免扫描形同虚设。
#[test]
fn button_style_hover_scan_recognises_chain_shapes() {
    // 多行参数的按钮链：hover 在链尾，链首隔了若干参数行。
    let bad_multiline = r#"
let new_btn = IconButton::new(
    "tab-strip-quick-new",
    AppIcon::Ui(UiIcon::ADD),
)
.render()
.hover(|s| s.bg(p.list_hover))
.on_click(handler);
"#;
    assert_eq!(style_hover_on_button_lines(bad_multiline), vec![7]);

    // 单行按钮链。
    let bad_inline = "let b = Button::new(\"x\").ghost().hover(|s| s.bg(c));";
    assert_eq!(style_hover_on_button_lines(bad_inline), vec![1]);

    // 悬停底色挂在外层容器上：链首是 div，不含按钮构造。
    let good_wrapped = r#"
h_flex()
    .items_center()
    .child(
        div()
            .rounded(radius)
            .hover(|s| s.bg(p.list_hover))
            .child(new_btn),
    )
    .into_any_element()
"#;
    assert!(style_hover_on_button_lines(good_wrapped).is_empty());

    // 普通 div 行的悬停不受影响。
    let good_div = r#"
let card = v_flex()
    .w_full()
    .rounded_md()
    .hover(|s| s.bg(p.surface.pressed));
"#;
    assert!(style_hover_on_button_lines(good_div).is_empty());
}
