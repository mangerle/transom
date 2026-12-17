//! AI Markdown 外部链接协议白名单与安全打开策略。
//!
//! 设计原理（Why）：
//! - 模型输出属于不可信外部内容，`javascript:`、`data:`、`file:` 等协议在桌面端可能触发
//!   脚本执行、任意本地文件访问或绕过系统确认，因此链接渲染与点击两层都只放行白名单协议；
//! - 白名单仅允许 `http`、`https` 与 `mailto`，并在渲染层把非白名单链接降级为普通文本，
//!   避免出现看似可点击但实际被拦截的误导性链接。

/// 判断 Markdown 链接是否属于允许打开的安全协议白名单。
pub(in crate::app::ai) fn is_safe_markdown_link(raw: &str) -> bool {
    let url = raw.trim();
    if url.is_empty() || url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return false;
    }
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    if scheme.is_empty()
        || !scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return false;
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => rest.starts_with("//") && rest.len() > 2,
        "mailto" => rest.contains('@'),
        _ => false,
    }
}

/// 截断并清理日志中的链接文本，避免日志注入与超长输出。
fn safe_link_for_log(raw: &str) -> String {
    raw.chars()
        .filter(|ch| !ch.is_control())
        .take(200)
        .collect::<String>()
}

/// 仅在协议通过白名单后调用系统默认应用打开链接。
pub(in crate::app::ai) fn open_markdown_link(raw: &str) {
    let url = raw.trim();
    if !is_safe_markdown_link(url) {
        log::warn!("已拦截不安全的 Markdown 链接: {}", safe_link_for_log(url));
        return;
    }
    if let Err(error) = transom_platform::opener::open_with_default_app(url) {
        log::warn!(
            "打开 Markdown 链接失败，地址: {}，原因: {error}",
            safe_link_for_log(url)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::is_safe_markdown_link;

    #[test]
    fn allows_only_http_https_and_mailto_links() {
        assert!(is_safe_markdown_link("https://example.com/path?a=1"));
        assert!(is_safe_markdown_link("HTTP://example.com"));
        assert!(is_safe_markdown_link("mailto:ops@example.com"));
        assert!(!is_safe_markdown_link("javascript:alert(1)"));
        assert!(!is_safe_markdown_link("data:text/html,<script>"));
        assert!(!is_safe_markdown_link("file:///etc/passwd"));
        assert!(!is_safe_markdown_link("vbscript:msgbox(1)"));
        assert!(!is_safe_markdown_link("ssh://root@example.com"));
        assert!(!is_safe_markdown_link("//evil.example"));
        assert!(!is_safe_markdown_link("/relative/path"));
        assert!(!is_safe_markdown_link("https://example.com/\n注入"));
        assert!(!is_safe_markdown_link("https://"));
        assert!(!is_safe_markdown_link("mailto:"));
    }
}
