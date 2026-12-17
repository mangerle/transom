//! 跨层共享的文本 Token 估算基准。
//!
//! 设计原理（Why）：运行时上下文账本与界面历史会话兜底估算必须使用同一套
//! 确定性估算规则，否则同一段文本在实时与恢复路径下会得到不同数值。估算器放在
//! 契约层后，`transom-ai` 与 `transom-ui` 共享单一实现。

/// 压缩摘要注入模型历史时使用的统一前缀。
pub const COMPACTION_SUMMARY_PREFIX: &str = "[早期对话压缩摘要]\n";

/// 判断字符是否属于按单 Token 估算的东亚宽字符范围。
fn is_wide_token_char(ch: char) -> bool {
    matches!(
        u32::from(ch),
        0x1100..=0x11FF
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
    )
}

/// 估算文本 Token 数量：宽字符（中文/日文/韩文）按 1 字符 1 Token，
/// ASCII 按约 4 字符 1 Token，其他非 ASCII 字符按 2 字符 1 Token。
///
/// 设计原理（Why）：按 3 字符统一取整会把中文低估约 2-3 倍；分类估算在常见
/// 中英混排、JSON 与代码文本上更接近主流分词器，同时保持零依赖与确定性。
pub fn estimate_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut tokens = 0u64;
    let mut ascii = 0u64;
    let mut other = 0u64;
    for ch in text.chars() {
        if is_wide_token_char(ch) {
            tokens = tokens.saturating_add(1);
        } else if ch.is_ascii() {
            ascii = ascii.saturating_add(1);
        } else {
            other = other.saturating_add(1);
        }
    }
    tokens = tokens.saturating_add(ascii.saturating_add(3) / 4);
    tokens = tokens.saturating_add(other.saturating_add(1) / 2);
    u32::try_from(tokens.max(1)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::estimate_tokens;

    #[test]
    fn estimates_cjk_and_ascii_with_script_aware_heuristic() {
        assert_eq!(estimate_tokens(""), 0);
        let chinese = estimate_tokens("修复支付服务可用性");
        assert!(chinese >= 8, "中文应按接近单字单 Token 估算: {chinese}");
        let ascii = estimate_tokens("systemctl status nginx");
        assert!(ascii <= 8, "ASCII 应按约 4 字符 1 Token 估算: {ascii}");
        assert!(chinese > ascii);
    }
}
