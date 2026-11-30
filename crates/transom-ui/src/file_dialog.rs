//! 系统文件对话框的异步封装。
//!
//! # 设计原理（Why）
//! - rfd 的同步接口（`FileDialog::pick_file` / `save_file` / `pick_folder`）会在
//!   调用线程上跑一段 Win32 模态消息循环。这段循环会把窗口消息重新派发回 GPUI，
//!   而此刻外层正在处理的点击事件已经持有 `App` 的可变借用，GPUI 随即报
//!   `RefCell already borrowed` 并 panic，Windows 上表现为"点按钮后整个窗口消失"。
//! - `AsyncFileDialog` 把真正的对话框放到 rfd 自己的线程上（COM 也在那边初始化为
//!   STA），只通过 oneshot 把结果送回，GPUI 主线程的事件循环不会再被重入。
//! - 因此本模块只暴露 async 版本：新增文件选择一律走这里，禁止在 UI 线程上再直接
//!   调用 `rfd::FileDialog` 的同步方法。
//!
//! # 代价与局限
//! 调用方必须把"选完文件之后的逻辑"挪进 GPUI 任务里（`cx.spawn` / `cx.spawn_in`
//! + `update` / `update_in`），不能在同一个同步函数里先弹框再接着用结果：
//!
//! ```ignore
//! let dialog = rfd::AsyncFileDialog::new().add_filter("JSON", &["json"]);
//! cx.spawn(async move |this, cx| {
//!     let Some(path) = crate::file_dialog::pick_file(dialog).await else { return };
//!     let _ = this.update(cx, |view, cx| view.use_path(path, cx));
//! })
//! .detach();
//! ```

use rfd::{AsyncFileDialog, FileHandle};
use std::path::PathBuf;

/// 把 rfd 的文件句柄换成纯路径：调用方只关心路径，句柄的其余能力（读流等）
/// 在系统对话框场景用不到，留着反而逼调用方持有 rfd 类型。
fn path_of(handle: FileHandle) -> PathBuf {
    handle.path().to_path_buf()
}

/// 弹出"打开文件"对话框，返回用户选中的路径；取消时返回 `None`。
pub(crate) async fn pick_file(dialog: AsyncFileDialog) -> Option<PathBuf> {
    dialog.pick_file().await.map(path_of)
}

/// 弹出"打开文件"对话框的多选版本；取消时返回 `None`。
pub(crate) async fn pick_files(dialog: AsyncFileDialog) -> Option<Vec<PathBuf>> {
    dialog
        .pick_files()
        .await
        .map(|handles| handles.into_iter().map(path_of).collect())
}

/// 弹出"选择目录"对话框；取消时返回 `None`。
pub(crate) async fn pick_folder(dialog: AsyncFileDialog) -> Option<PathBuf> {
    dialog.pick_folder().await.map(path_of)
}

/// 弹出"保存文件"对话框，取消时返回 `None`。
pub(crate) async fn save_file(dialog: AsyncFileDialog) -> Option<PathBuf> {
    dialog.save_file().await.map(path_of)
}

#[cfg(test)]
mod tests {
    /// 回归护栏：同步 `FileDialog` 会在 UI 线程重入 GPUI 消息循环并 panic
    /// （Windows 上表现为点按钮后窗口直接消失）。全仓库只允许本模块提到同步
    /// 类型名，其余位置一律走上面的异步封装。
    #[test]
    fn no_sync_file_dialog_outside_this_module() {
        // 拆成两段拼出关键字，避免本测试自身被扫描命中。
        let needle = concat!("rfd::", "FileDialog");
        let mut offenders = Vec::new();
        for relative in ["crates", "apps"] {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(relative);
            for path in rust_sources(&root) {
                let file_name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                if file_name == "file_dialog.rs" {
                    continue;
                }
                if let Ok(content) = std::fs::read_to_string(&path)
                    && content.contains(needle)
                {
                    offenders.push(path.display().to_string());
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "同步文件对话框会导致 GPUI 借用冲突崩溃，请改用 crate::file_dialog 的异步封装: {offenders:#?}"
        );
    }

    /// 递归收集 `.rs` 源码；跳过 `target` 目录。
    fn rust_sources(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&current) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().and_then(|name| name.to_str()) != Some("target") {
                        stack.push(path);
                    }
                } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                    out.push(path);
                }
            }
        }
        out
    }
}
