//! 云端同步：端点传输（WebDAV/S3）、S3 请求签名与加密备份的推送拉取编排。

mod error;
mod git;
mod process;
mod s3;
mod service;
mod sigv4;
mod webdav;

pub use error::SyncError;
pub use git::{GIT_SYNC_FILE, GitAuth, sync_git_blocking};
pub use service::CloudSyncService;

use std::net::IpAddr;
use transom_core::{AppError, SYNC_MAX_DOCUMENT_BYTES};
use webdav::http_error;

/// 判断同步端点 URL 是否满足传输协议安全策略。
///
/// `https://` 始终允许；`http://` 仅在目标为本机回环地址（`localhost` / `127.0.0.1` / `::1`）
/// 或用户显式开启 `allow_insecure_http` 时允许，其余协议一律拒绝。
pub(crate) fn is_url_transport_allowed(url: &reqwest::Url, allow_insecure_http: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => allow_insecure_http || is_loopback_host(url.host_str()),
        _ => false,
    }
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// 流式读取响应体并强制大小上限，杜绝把不可信端点的超大响应整体读入内存。
///
/// 响应头声明的大小先做快速拦截，随后分块累计计数兜底（Content-Length
/// 可能缺失或被中间设备改写）。
async fn download_limited(response: reqwest::Response, host: &str) -> Result<Vec<u8>, AppError> {
    if let Some(length) = response.content_length()
        && length > SYNC_MAX_DOCUMENT_BYTES
    {
        return Err(too_large(host, length));
    }
    let mut buffer = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(64 * 1024)
            .min(SYNC_MAX_DOCUMENT_BYTES) as usize,
    );
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| http_error("从云端同步端点读取备份", host, error))?
    {
        let total = (buffer.len() as u64).saturating_add(chunk.len() as u64);
        if total > SYNC_MAX_DOCUMENT_BYTES {
            return Err(too_large(host, total));
        }
        buffer.extend_from_slice(&chunk);
    }
    Ok(buffer)
}

fn too_large(host: &str, length: u64) -> AppError {
    SyncError::TooLarge {
        endpoint: host.to_string(),
        actual: length,
        limit: SYNC_MAX_DOCUMENT_BYTES,
    }
    .into()
}
