//! 镜像归档导出与导入交互动作（Save / Load）。
//!
//! 设计原理（Why）：
//! - 镜像另存为 Tar 归档（Save）：通过系统文件保存对话框选取目标路径，流式从 Docker 引擎拉取镜像数据并写入本地磁盘；
//! - 镜像从本地 Tar 导入（Load）：选取本地 Tar/Tar.gz 归档并流式载入 Docker 引擎；
//! - 发送追踪命令并设置通知文案，让用户获得即时操作反馈。

use super::*;

impl ContainerWorkspace {
    /// 导出指定镜像为本地 Tar 归档文件（Save）。
    pub(crate) fn save_image(&mut self, id: String, cx: &mut Context<Self>) {
        let reference = self
            .state
            .images
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.display_name())
            .unwrap_or(id);

        let default_name = format!("{}.tar", reference.replace(['/', ':'], "_"));
        // 保存对话框走异步封装：同步 rfd 会在 UI 线程重入消息循环并触发 GPUI 借用冲突。
        let dialog = rfd::AsyncFileDialog::new()
            .set_file_name(&default_name)
            .add_filter("Tar Archive", &["tar"]);
        cx.spawn(async move |this, cx| {
            let Some(local_path) = crate::file_dialog::save_file(dialog).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let request_id = ContainerRequestId::new();
                this.state.notice = Some(rust_i18n::t!("container.transfer.start").to_string());
                this.send_tracked(
                    request_id,
                    ContainerCommand::SaveImage {
                        tab_id: this.tab_id,
                        request_id,
                        image: reference,
                        local_path,
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }

    /// 从本地 Tar 归档文件导入镜像（Load）。
    pub(crate) fn load_image(&mut self, cx: &mut Context<Self>) {
        let dialog =
            rfd::AsyncFileDialog::new().add_filter("Docker Image", &["tar", "tar.gz", "tgz"]);
        cx.spawn(async move |this, cx| {
            let Some(local_path) = crate::file_dialog::pick_file(dialog).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let request_id = ContainerRequestId::new();
                this.state.notice = Some(rust_i18n::t!("container.transfer.start").to_string());
                this.send_tracked(
                    request_id,
                    ContainerCommand::LoadImage {
                        tab_id: this.tab_id,
                        request_id,
                        local_path,
                    },
                );
                cx.notify();
            });
        })
        .detach();
    }
}
