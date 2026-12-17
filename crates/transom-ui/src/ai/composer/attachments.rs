//! AI 输入区多模态附件：长文本自动转文档、本地文件流式限长读取与图片缩放编码。

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::gpui::{ClipboardEntry, ClipboardItem};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, CustomIcon, UiIcon};

use super::attachment_budget::{
    AttachmentBudgetError, MAX_ATTACHMENTS_PER_MESSAGE, validate_attachment_addition,
    validate_attachment_budget,
};
use super::attachment_loader::{load_attachment_from_image_bytes, load_attachment_from_path};
use crate::app::ai::view::AiAssistantView;
use crate::app::spawn_blocking_local;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 单次输入增量超过此字节数且总长度/行数达标时，自动折叠为文档附件。
pub(in crate::app::ai) const AUTO_DOC_MIN_DELTA: usize = 600;
const AUTO_DOC_MIN_CHARS: usize = 1_200;
const AUTO_DOC_MIN_LINES: usize = 15;
/// 输入框待发送的附件条目。
#[derive(Clone, Debug)]
pub(crate) enum ComposerAttachment {
    PastedDoc {
        id: String,
        title: String,
        content: String,
        lines: usize,
        chars: usize,
    },
    File {
        id: String,
        name: String,
        content: String,
        bytes: usize,
    },
    Image {
        id: String,
        name: String,
        media_type: String,
        base64: String,
        width: u32,
        height: u32,
        thumb: Option<Arc<RenderImage>>,
    },
    /// 来自终端选区或报错命令块的紧凑上下文芯片（携带主机、目录与退出码）。
    TerminalContext {
        id: String,
        host: String,
        cwd: Option<String>,
        exit_code: Option<i32>,
        command: Option<String>,
        output: String,
    },
}

impl ComposerAttachment {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::PastedDoc { id, .. }
            | Self::File { id, .. }
            | Self::Image { id, .. }
            | Self::TerminalContext { id, .. } => id,
        }
    }

    fn chip_label(&self) -> String {
        match self {
            Self::PastedDoc {
                title,
                lines,
                chars,
                ..
            } => format!("{title} · {lines}L / {chars}c"),
            Self::File { name, bytes, .. } => format!("{name} · {} KB", (*bytes).div_ceil(1024)),
            Self::Image {
                name,
                width,
                height,
                ..
            } => format!("{name} · {width}x{height}"),
            Self::TerminalContext {
                host,
                exit_code,
                command,
                ..
            } => {
                let mut parts = vec![host.clone()];
                if let Some(code) = exit_code {
                    parts.push(format!("exit {code}"));
                }
                if let Some(cmd) = command.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let short: String = cmd.chars().take(24).collect();
                    parts.push(short);
                } else {
                    parts.push(rust_i18n::t!("ai.att_terminal_ctx").to_string());
                }
                parts.join(" · ")
            }
        }
    }

    fn icon(&self) -> AppIcon {
        match self {
            Self::PastedDoc { .. } | Self::File { .. } => AppIcon::Ui(UiIcon::LIST_FILES),
            Self::Image { .. } => AppIcon::Custom(CustomIcon::IMAGE),
            Self::TerminalContext { .. } => AppIcon::Domain(transom_ui_icons::DomainIcon::TERMINAL),
        }
    }
}

/// 判断本次输入变化是否属于大段文本粘贴，满足条件时自动转为文档附件。
pub(in crate::app::ai) fn should_convert_paste_to_doc(prev_len: usize, new_text: &str) -> bool {
    let delta = new_text.len().saturating_sub(prev_len);
    if delta < AUTO_DOC_MIN_DELTA {
        return false;
    }
    new_text.chars().count() >= AUTO_DOC_MIN_CHARS || new_text.lines().count() >= AUTO_DOC_MIN_LINES
}

/// 打包后的待发送多模态附件数据。
pub(in crate::app::ai) struct PackedAttachments {
    pub(in crate::app::ai) images: Vec<(String, String)>,
    pub(in crate::app::ai) text: Option<(String, String)>,
}

/// 将所有待发送附件打包为 `images_base64` `(media_type, base64)` 与 `attachment_text` `(title, content)`。
pub(in crate::app::ai) fn pack_attachments_for_request(
    attachments: &[ComposerAttachment],
) -> Result<PackedAttachments, AttachmentBudgetError> {
    validate_attachment_budget(attachments)?;
    let image_count = attachments
        .iter()
        .filter(|attachment| matches!(attachment, ComposerAttachment::Image { .. }))
        .count();
    let document_count = attachments.len().saturating_sub(image_count);
    let mut images = Vec::with_capacity(image_count);
    let mut docs = Vec::with_capacity(document_count);
    let mut titles = Vec::with_capacity(document_count);
    for att in attachments {
        match att {
            ComposerAttachment::Image {
                media_type, base64, ..
            } => images.push((media_type.clone(), base64.clone())),
            ComposerAttachment::PastedDoc { title, content, .. } => {
                titles.push(title.clone());
                docs.push(format!("--- {title} ---\n{content}"));
            }
            ComposerAttachment::File { name, content, .. } => {
                titles.push(name.clone());
                docs.push(format!("--- {name} ---\n{content}"));
            }
            ComposerAttachment::TerminalContext {
                host,
                cwd,
                exit_code,
                command,
                output,
                ..
            } => {
                let title =
                    rust_i18n::t!("ai.att_terminal_ctx_host", host = host.as_str()).to_string();
                titles.push(title.clone());
                let mut meta = vec![format!("host: {host}")];
                if let Some(c) = cwd.as_deref().filter(|s| !s.is_empty()) {
                    meta.push(format!("cwd: {c}"));
                }
                if let Some(code) = exit_code {
                    meta.push(format!("exit_code: {code}"));
                }
                if let Some(cmd) = command.as_deref().filter(|s| !s.is_empty()) {
                    meta.push(format!("command: {cmd}"));
                }
                docs.push(format!("--- {title} [{}] ---\n{output}", meta.join(", ")));
            }
        }
    }
    let text = (!docs.is_empty()).then(|| (titles.join(", "), docs.join("\n\n")));
    Ok(PackedAttachments { images, text })
}

/// 在输入框上方渲染待发送附件卡片预览条（图片支持缩略图与点击预览）。
pub(in crate::app::ai) fn render_attachment_chips(
    attachments: &[ComposerAttachment],
    p: &Palette,
    on_remove: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    on_preview_image: impl Fn(String, String, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let mut row = h_flex()
        .w_full()
        .px(rems(space::SM))
        .pt(rems(space::XS))
        .gap(rems(space::XS))
        .flex_wrap();
    for (idx, att) in attachments.iter().enumerate() {
        let id = att.id().to_owned();
        let remove = on_remove.clone();
        let remove_label = rust_i18n::t!("ai.attachment_remove").to_string();
        let leading: AnyElement = match att {
            ComposerAttachment::Image {
                thumb: Some(thumb), ..
            } => div()
                .w(px(26.0))
                .h(px(26.0))
                .flex_shrink_0()
                .rounded(p.radius.sm)
                .overflow_hidden()
                .bg(p.surface.floating)
                .child(
                    img(ImageSource::Render(thumb.clone()))
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
            _ => div()
                .p(px(4.0))
                .rounded(p.radius.sm)
                .bg(p.surface.floating)
                .text_color(p.primary)
                .child(AppIconElement::new(att.icon()).small())
                .into_any_element(),
        };
        let mut chip = h_flex()
            .id(("ai-att-chip", idx))
            .px(rems(space::XS))
            .py(rems(space::XXS))
            .gap(rems(space::XS))
            .items_center()
            .rounded(p.radius.md)
            .bg(p.secondary)
            .border_1()
            .border_color(p.divider(p.border));
        if let ComposerAttachment::Image { name, base64, .. } = att {
            let preview = on_preview_image.clone();
            let title = name.clone();
            let payload = base64.clone();
            chip = chip
                .cursor_pointer()
                .hover(|s| s.bg(p.surface.hover).border_color(p.primary.opacity(0.6)))
                .on_click(move |_, w, cx| preview(title.clone(), payload.clone(), w, cx));
        }
        let chip = chip
            .child(leading)
            .child(
                v_flex().gap(px(1.0)).child(
                    div()
                        .max_w(px(140.0))
                        .truncate()
                        .text_size(rems(typography::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.foreground)
                        .child(att.chip_label()),
                ),
            )
            .child(
                Button::new(("ai-att-rm", idx))
                    .ghost()
                    .accessibility_label(remove_label)
                    .child(AppIconElement::new(AppIcon::Ui(UiIcon::CLOSE)).small())
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        remove(id.clone(), w, cx);
                    }),
            );
        row = row.child(chip);
    }
    row.into_any_element()
}

impl AiAssistantView {
    /// 当前后端是否声明支持图片输入。
    pub(in crate::app::ai) fn image_input_allowed(&self) -> bool {
        if let Some(agent) = self.active_acp_agent() {
            return agent.capabilities.image_input;
        }
        self.state
            .config
            .settings
            .resolve_model(&self.state.config.selected_model_id)
            .is_some_and(|(_, model)| model.vision)
    }

    /// 按消息级预算追加单个附件；失败时保留原附件集合并返回明确原因。
    pub(in crate::app::ai) fn try_append_attachment(
        &mut self,
        attachment: ComposerAttachment,
    ) -> Result<(), AttachmentBudgetError> {
        if matches!(attachment, ComposerAttachment::Image { .. }) && !self.image_input_allowed() {
            return Err(AttachmentBudgetError::image_unsupported());
        }
        validate_attachment_addition(&self.state.composer.pending_attachments, &attachment)?;
        self.state.composer.pending_attachments.push(attachment);
        Ok(())
    }

    /// 将大段输入转为粘贴文档附件；失败时不修改输入区或既有附件。
    pub(in crate::app::ai) fn try_append_pasted_doc(
        &mut self,
        title: String,
        content: String,
        lines: usize,
        chars: usize,
    ) -> Result<(), AttachmentBudgetError> {
        self.try_append_attachment(ComposerAttachment::PastedDoc {
            id: uuid::Uuid::new_v4().to_string(),
            title,
            content,
            lines,
            chars,
        })
    }

    /// 处理粘贴事件：若剪贴板包含图片或文件则异步转为附件并拦截，纯文本放行。
    pub(in crate::app::ai) fn handle_paste_item(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut image_payloads: Vec<Vec<u8>> = Vec::new();
        let mut path_payloads: Vec<PathBuf> = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(img) => image_payloads.push(img.bytes.clone()),
                ClipboardEntry::ExternalPaths(ext) => {
                    path_payloads.extend(ext.paths().iter().cloned());
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if image_payloads.is_empty() && path_payloads.is_empty() {
            return false;
        }
        let incoming_count = image_payloads.len().saturating_add(path_payloads.len());
        if self
            .state
            .composer
            .pending_attachments
            .len()
            .saturating_add(incoming_count)
            > MAX_ATTACHMENTS_PER_MESSAGE
        {
            self.state.view.status_error = Some(
                rust_i18n::t!(
                    "ai.attachment_limit_count",
                    actual = self
                        .state
                        .composer
                        .pending_attachments
                        .len()
                        .saturating_add(incoming_count),
                    limit = MAX_ATTACHMENTS_PER_MESSAGE
                )
                .to_string(),
            );
            cx.notify();
            return true;
        }
        let seq_base = self.state.composer.pending_attachments.len() + 1;
        self.tasks.attachment = Some(cx.spawn_in(window, async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                let mut out = Vec::new();
                for (i, bytes) in image_payloads.into_iter().enumerate() {
                    out.push(load_attachment_from_image_bytes(&bytes, seq_base + i));
                }
                for path in path_payloads {
                    out.push(load_attachment_from_path(&path));
                }
                out
            })
            .await;
            if this
                .update(cx, |this, cx| {
                    match loaded {
                        Some(loaded) => {
                            for res in loaded {
                                match res {
                                    Ok(att) => {
                                        if let Err(error) = this.try_append_attachment(att) {
                                            this.state.view.status_error =
                                                Some(error.user_message());
                                        }
                                    }
                                    Err(err) => this.state.view.status_error = Some(err),
                                }
                            }
                        }
                        None => {
                            this.state.view.status_error =
                                Some(rust_i18n::t!("ai.background_task_failed").to_string());
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("AI 附件读取完成时视图已关闭，结果被丢弃");
            }
        }));
        true
    }

    /// 处理拖入输入区的文件与图片。
    pub(in crate::app::ai) fn handle_dropped_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let incoming_count = paths.len();
        if self
            .state
            .composer
            .pending_attachments
            .len()
            .saturating_add(incoming_count)
            > MAX_ATTACHMENTS_PER_MESSAGE
        {
            self.state.view.status_error = Some(
                rust_i18n::t!(
                    "ai.attachment_limit_count",
                    actual = self
                        .state
                        .composer
                        .pending_attachments
                        .len()
                        .saturating_add(incoming_count),
                    limit = MAX_ATTACHMENTS_PER_MESSAGE
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.tasks.attachment = Some(cx.spawn_in(window, async move |this, cx| {
            let loaded = spawn_blocking_local(move || {
                paths
                    .into_iter()
                    .map(|p| load_attachment_from_path(&p))
                    .collect::<Vec<_>>()
            })
            .await;
            if this
                .update(cx, |this, cx| {
                    match loaded {
                        Some(loaded) => {
                            for res in loaded {
                                match res {
                                    Ok(att) => {
                                        if let Err(error) = this.try_append_attachment(att) {
                                            this.state.view.status_error =
                                                Some(error.user_message());
                                        }
                                    }
                                    Err(err) => this.state.view.status_error = Some(err),
                                }
                            }
                        }
                        None => {
                            this.state.view.status_error =
                                Some(rust_i18n::t!("ai.background_task_failed").to_string());
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                log::debug!("AI 拖入附件读取完成时视图已关闭，结果被丢弃");
            }
        }));
    }

    pub(in crate::app::ai) fn remove_attachment(&mut self, id: &str, cx: &mut Context<Self>) {
        self.state
            .composer
            .pending_attachments
            .retain(|a| a.id() != id);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "attachments_tests.rs"]
mod tests;
