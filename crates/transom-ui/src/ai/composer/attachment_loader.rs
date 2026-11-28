//! AI 附件的本地文件与剪贴板图片加载器。
//!
//! 设计原理（Why）：文件读取必须在阻塞线程池完成，并且对普通文件、特殊文件
//! 和剪贴板原始图片都执行硬上限。读取时多读一个字节以识别超限，避免 `take`
//! 恰好截断在阈值处后把残缺内容误当成完整附件。

use super::attachments::ComposerAttachment;
use super::image::PreparedImage;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;

const MAX_TEXT_ATTACHMENT_BYTES: u64 = 256 * 1024;
const MAX_IMAGE_RAW_BYTES: u64 = 20 * 1024 * 1024;

fn is_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
            )
        })
        .unwrap_or(false)
}

fn build_image_attachment(id: String, name: String, prepared: PreparedImage) -> ComposerAttachment {
    let thumb =
        crate::sftp::preview::thumbnail::decode_thumbnail(&prepared.bytes, 16_000_000, 240, 240)
            .ok();
    ComposerAttachment::Image {
        id,
        name,
        media_type: prepared.media_type.clone(),
        base64: prepared.to_base64(),
        width: prepared.width,
        height: prepared.height,
        thumb,
    }
}

/// 在后台线程池将剪贴板原始图片字节缩放编码为图片附件。
pub(in crate::app::ai) fn load_attachment_from_image_bytes(
    bytes: &[u8],
    seq: usize,
) -> Result<ComposerAttachment, String> {
    let name = format!("image-{seq}.png");
    if bytes.len() as u64 > MAX_IMAGE_RAW_BYTES {
        return Err(rust_i18n::t!(
            "ai.attachment_file_too_large",
            name = name,
            limit = MAX_IMAGE_RAW_BYTES
        )
        .to_string());
    }
    let prepared = PreparedImage::prepare(bytes).map_err(|err| format!("{name}: {err}"))?;
    Ok(build_image_attachment(
        uuid::Uuid::new_v4().to_string(),
        name,
        prepared,
    ))
}

/// 在后台线程池安全读取本地文件或图片为附件（严格限制读取上限，防止 OOM）。
pub(in crate::app::ai) fn load_attachment_from_path(
    path: &Path,
) -> Result<ComposerAttachment, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment")
        .to_owned();
    let id = uuid::Uuid::new_v4().to_string();

    if is_image_ext(path) {
        let buf = read_bounded_file(path, &name, MAX_IMAGE_RAW_BYTES)?;
        let prepared = PreparedImage::prepare(&buf).map_err(|err| format!("{name}: {err}"))?;
        return Ok(build_image_attachment(id, name, prepared));
    }

    let buf = read_bounded_file(path, &name, MAX_TEXT_ATTACHMENT_BYTES)?;
    let nul_count = buf.iter().filter(|&&b| b == 0).count();
    if nul_count > 4 {
        return Err(rust_i18n::t!("ai.attachment_binary_unsupported", name = name).to_string());
    }
    let bytes = buf.len();
    let content = String::from_utf8(buf).map_err(|err| {
        rust_i18n::t!(
            "ai.attachment_text_encoding_invalid",
            name = name,
            reason = err
        )
        .to_string()
    })?;
    Ok(ComposerAttachment::File {
        id,
        name,
        content,
        bytes,
    })
}

fn read_bounded_file(path: &Path, name: &str, limit: u64) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|err| format!("{name}: {err}"))?;
    let declared_len = file
        .metadata()
        .map_err(|err| format!("{name}: {err}"))?
        .len();
    if declared_len > limit {
        return Err(
            rust_i18n::t!("ai.attachment_file_too_large", name = name, limit = limit).to_string(),
        );
    }

    let capacity = usize::try_from(declared_len.min(limit)).map_err(|err| {
        rust_i18n::t!("ai.attachment_size_invalid", name = name, reason = err).to_string()
    })?;
    let mut buf = Vec::with_capacity(capacity);
    file.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| format!("{name}: {err}"))?;
    if buf.len() as u64 > limit {
        return Err(
            rust_i18n::t!("ai.attachment_file_too_large", name = name, limit = limit).to_string(),
        );
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::{MAX_TEXT_ATTACHMENT_BYTES, read_bounded_file};

    #[test]
    fn accepts_exact_limit_and_rejects_larger_file() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let limit = usize::try_from(MAX_TEXT_ATTACHMENT_BYTES).expect("测试上限应可转换");

        let exact_path = dir.path().join("exact.log");
        std::fs::write(&exact_path, vec![b'x'; limit]).expect("写入边界文件失败");
        let exact = read_bounded_file(&exact_path, "exact.log", MAX_TEXT_ATTACHMENT_BYTES)
            .expect("恰好达到上限的文件应可读取");
        assert_eq!(exact.len(), limit);

        let oversized_path = dir.path().join("oversized.log");
        std::fs::write(&oversized_path, vec![b'x'; limit + 1]).expect("写入超限文件失败");
        let error = read_bounded_file(&oversized_path, "oversized.log", MAX_TEXT_ATTACHMENT_BYTES)
            .expect_err("超过读取上限必须失败");
        assert!(error.contains("oversized.log"));
    }
}
