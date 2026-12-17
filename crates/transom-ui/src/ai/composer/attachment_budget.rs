//! AI 消息附件的数量、载荷、Base64 与上下文 Token 预算。
//!
//! 设计原理（Why）：单文件上限只能阻止单个超大文件，无法阻止用户一次消息携带
//! 大量文件或图片。这里在附件进入输入区和最终打包时执行同一套消息级预算，
//! 超限时保留既有内容并返回明确错误，绝不静默截断用户数据。

use super::attachments::ComposerAttachment;

/// 单条消息允许携带的附件数量。
pub(in crate::app::ai) const MAX_ATTACHMENTS_PER_MESSAGE: usize = 8;
/// 单条消息附件原始载荷总字节上限（文本正文与图片解码后字节）。
pub(in crate::app::ai) const MAX_ATTACHMENT_PAYLOAD_BYTES: u64 = 8 * 1024 * 1024;
/// 单条消息图片 Base64 载荷总字节上限。
pub(in crate::app::ai) const MAX_ATTACHMENT_BASE64_BYTES: u64 = 12 * 1024 * 1024;
/// 单条消息附件的保守上下文 Token 估算上限。
pub(in crate::app::ai) const MAX_ATTACHMENT_CONTEXT_TOKENS: u64 = 64_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachmentLimitKind {
    Count,
    PayloadBytes,
    Base64Bytes,
    ContextTokens,
    ImageUnsupported,
}

/// 附件消息级预算超限原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::ai) struct AttachmentBudgetError {
    kind: AttachmentLimitKind,
    actual: u64,
    limit: u64,
}

impl AttachmentBudgetError {
    /// 当前模型或 ACP Agent 未声明图片能力时返回明确拒绝错误。
    pub(in crate::app::ai) fn image_unsupported() -> Self {
        Self {
            kind: AttachmentLimitKind::ImageUnsupported,
            actual: 0,
            limit: 0,
        }
    }

    /// 构造本地化用户提示；错误本身不直接记录日志，避免重复报告。
    pub(in crate::app::ai) fn user_message(self) -> String {
        match self.kind {
            AttachmentLimitKind::Count => rust_i18n::t!(
                "ai.attachment_limit_count",
                actual = self.actual,
                limit = self.limit
            ),
            AttachmentLimitKind::PayloadBytes => rust_i18n::t!(
                "ai.attachment_limit_payload_bytes",
                actual = self.actual,
                limit = self.limit
            ),
            AttachmentLimitKind::Base64Bytes => rust_i18n::t!(
                "ai.attachment_limit_base64_bytes",
                actual = self.actual,
                limit = self.limit
            ),
            AttachmentLimitKind::ContextTokens => rust_i18n::t!(
                "ai.attachment_limit_context_tokens",
                actual = self.actual,
                limit = self.limit
            ),
            AttachmentLimitKind::ImageUnsupported => {
                rust_i18n::t!("ai.image_input_unsupported_acp")
            }
        }
        .to_string()
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct AttachmentUsage {
    count: u64,
    payload_bytes: u64,
    base64_bytes: u64,
    estimated_tokens: u64,
}

impl AttachmentUsage {
    fn add(&mut self, attachment: &ComposerAttachment) {
        self.count = self.count.saturating_add(1);
        self.payload_bytes = self
            .payload_bytes
            .saturating_add(attachment_payload_bytes(attachment));
        self.base64_bytes = self
            .base64_bytes
            .saturating_add(attachment_base64_bytes(attachment));
        self.estimated_tokens = self
            .estimated_tokens
            .saturating_add(attachment_estimated_tokens(attachment));
    }

    fn validate(self) -> Result<(), AttachmentBudgetError> {
        let count_limit = MAX_ATTACHMENTS_PER_MESSAGE as u64;
        if self.count > count_limit {
            return Err(AttachmentBudgetError {
                kind: AttachmentLimitKind::Count,
                actual: self.count,
                limit: count_limit,
            });
        }
        if self.payload_bytes > MAX_ATTACHMENT_PAYLOAD_BYTES {
            return Err(AttachmentBudgetError {
                kind: AttachmentLimitKind::PayloadBytes,
                actual: self.payload_bytes,
                limit: MAX_ATTACHMENT_PAYLOAD_BYTES,
            });
        }
        if self.base64_bytes > MAX_ATTACHMENT_BASE64_BYTES {
            return Err(AttachmentBudgetError {
                kind: AttachmentLimitKind::Base64Bytes,
                actual: self.base64_bytes,
                limit: MAX_ATTACHMENT_BASE64_BYTES,
            });
        }
        if self.estimated_tokens > MAX_ATTACHMENT_CONTEXT_TOKENS {
            return Err(AttachmentBudgetError {
                kind: AttachmentLimitKind::ContextTokens,
                actual: self.estimated_tokens,
                limit: MAX_ATTACHMENT_CONTEXT_TOKENS,
            });
        }
        Ok(())
    }
}

/// 校验一组附件是否满足消息级数量、字节和上下文预算。
pub(in crate::app::ai) fn validate_attachment_budget(
    attachments: &[ComposerAttachment],
) -> Result<(), AttachmentBudgetError> {
    let mut usage = AttachmentUsage::default();
    for attachment in attachments {
        usage.add(attachment);
    }
    usage.validate()
}

pub(in crate::app::ai) fn validate_attachment_addition(
    attachments: &[ComposerAttachment],
    candidate: &ComposerAttachment,
) -> Result<(), AttachmentBudgetError> {
    let mut usage = AttachmentUsage::default();
    for attachment in attachments {
        usage.add(attachment);
    }
    usage.add(candidate);
    usage.validate()
}

fn attachment_payload_bytes(attachment: &ComposerAttachment) -> u64 {
    match attachment {
        ComposerAttachment::PastedDoc { content, .. } => content.len() as u64,
        ComposerAttachment::File { bytes, .. } => *bytes as u64,
        ComposerAttachment::Image { base64, .. } => (base64.len() as u64).saturating_mul(3) / 4,
        ComposerAttachment::TerminalContext { output, .. } => output.len() as u64,
    }
}

fn attachment_base64_bytes(attachment: &ComposerAttachment) -> u64 {
    match attachment {
        ComposerAttachment::Image { base64, .. } => base64.len() as u64,
        _ => 0,
    }
}

fn attachment_estimated_tokens(attachment: &ComposerAttachment) -> u64 {
    const ATTACHMENT_OVERHEAD_TOKENS: u64 = 16;
    let content_tokens = match attachment {
        ComposerAttachment::PastedDoc { title, content, .. } => {
            estimate_text_tokens(title).saturating_add(estimate_text_tokens(content))
        }
        ComposerAttachment::File { name, content, .. } => {
            estimate_text_tokens(name).saturating_add(estimate_text_tokens(content))
        }
        ComposerAttachment::Image { width, height, .. } => estimate_image_tokens(*width, *height),
        ComposerAttachment::TerminalContext {
            host,
            cwd,
            command,
            output,
            ..
        } => {
            let mut tokens =
                estimate_text_tokens(host).saturating_add(estimate_text_tokens(output));
            if let Some(cwd) = cwd {
                tokens = tokens.saturating_add(estimate_text_tokens(cwd));
            }
            if let Some(command) = command {
                tokens = tokens.saturating_add(estimate_text_tokens(command));
            }
            tokens
        }
    };
    content_tokens.saturating_add(ATTACHMENT_OVERHEAD_TOKENS)
}

fn estimate_text_tokens(text: &str) -> u64 {
    let mut ascii_chars = 0u64;
    let mut non_ascii_chars = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_chars = ascii_chars.saturating_add(1);
        } else {
            non_ascii_chars = non_ascii_chars.saturating_add(1);
        }
    }
    ascii_chars.div_ceil(4).saturating_add(non_ascii_chars)
}

fn estimate_image_tokens(width: u32, height: u32) -> u64 {
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    pixels.div_ceil(512).max(85)
}

#[cfg(test)]
mod tests {
    use super::{
        AttachmentLimitKind, AttachmentUsage, MAX_ATTACHMENT_BASE64_BYTES,
        MAX_ATTACHMENT_CONTEXT_TOKENS, MAX_ATTACHMENT_PAYLOAD_BYTES, MAX_ATTACHMENTS_PER_MESSAGE,
        estimate_text_tokens,
    };

    #[test]
    fn validates_each_budget_dimension_independently() {
        let cases = [
            (
                AttachmentUsage {
                    count: MAX_ATTACHMENTS_PER_MESSAGE as u64 + 1,
                    ..Default::default()
                },
                AttachmentLimitKind::Count,
            ),
            (
                AttachmentUsage {
                    payload_bytes: MAX_ATTACHMENT_PAYLOAD_BYTES + 1,
                    ..Default::default()
                },
                AttachmentLimitKind::PayloadBytes,
            ),
            (
                AttachmentUsage {
                    base64_bytes: MAX_ATTACHMENT_BASE64_BYTES + 1,
                    ..Default::default()
                },
                AttachmentLimitKind::Base64Bytes,
            ),
            (
                AttachmentUsage {
                    estimated_tokens: MAX_ATTACHMENT_CONTEXT_TOKENS + 1,
                    ..Default::default()
                },
                AttachmentLimitKind::ContextTokens,
            ),
        ];

        for (usage, expected_kind) in cases {
            let error = usage.validate().expect_err("超限预算必须失败");
            assert_eq!(error.kind, expected_kind);
        }
    }

    #[test]
    fn token_estimate_counts_non_ascii_conservatively() {
        assert_eq!(estimate_text_tokens("12345678"), 2);
        assert_eq!(estimate_text_tokens("中文"), 2);
        assert!(estimate_text_tokens("中文中文") > estimate_text_tokens("abcdefgh"));
    }
}
