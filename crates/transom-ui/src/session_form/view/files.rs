//! 会话表单的私钥/证书文件选择。
//!
//! 对话框走 [`crate::file_dialog`] 的异步封装：同步 rfd 会在 UI 线程重入
//! 系统消息循环并触发 GPUI 借用冲突（Windows 上直接闪退）。选中的路径回到
//! UI 线程后写回表单输入框，不需要外壳参与。

use crate::session_form::SessionFormView;
use gpui_kit::*;

impl SessionFormView {
    /// 选择 SSH 私钥文件并回填路径。
    pub(crate) fn pick_private_key_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state().is_none() {
            return;
        }
        let title = rust_i18n::t!("form.pick_key").to_string();
        let dialog = rfd::AsyncFileDialog::new()
            .set_title(&title)
            .set_directory(crate::keys::default_ssh_dir());
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = crate::file_dialog::pick_file(dialog).await else {
                return;
            };
            let text = path.to_string_lossy().to_string();
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(form) = view.state() else {
                    return;
                };
                form.key_path
                    .update(cx, |state, cx| state.set_value(&text, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// 选择 CA 签发的用户证书文件（OpenSSH 惯例是 `私钥名-cert.pub`）。
    pub(crate) fn pick_certificate_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state().is_none() {
            return;
        }
        let title = rust_i18n::t!("form.pick_cert").to_string();
        let dialog = rfd::AsyncFileDialog::new()
            .set_title(&title)
            .set_directory(crate::keys::default_ssh_dir())
            .add_filter(rust_i18n::t!("form.cert_filter").to_string(), &["pub"]);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = crate::file_dialog::pick_file(dialog).await else {
                return;
            };
            let text = path.to_string_lossy().to_string();
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(form) = view.state() else {
                    return;
                };
                form.cert_path
                    .update(cx, |state, cx| state.set_value(&text, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    /// 选择本地终端工作目录并回填路径。
    pub(crate) fn pick_working_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.state() else {
            return;
        };
        let title = rust_i18n::t!("form.local.pick_dir").to_string();
        let mut dialog = rfd::AsyncFileDialog::new().set_title(&title);
        let current = form.local_working_dir.read(cx).value().trim().to_string();
        if !current.is_empty() {
            let path = std::path::PathBuf::from(&current);
            if path.is_dir() {
                dialog = dialog.set_directory(&path);
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = crate::file_dialog::pick_folder(dialog).await else {
                return;
            };
            let text = path.to_string_lossy().to_string();
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(form) = view.state() else {
                    return;
                };
                form.local_working_dir
                    .update(cx, |state, cx| state.set_value(&text, window, cx));
                cx.notify();
            });
        })
        .detach();
    }
}
