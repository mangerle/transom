//! RDP 连接序列驱动：拨号、安全层升级与 NLA / CredSSP 认证。
//!
//! 设计原理（Why）：将握手连接序列与主数据传输循环严格解耦。连接阶段各步骤
//! （X.224、MCS、TLS/CredSSP、Capabilities Exchange）依次流转，并统一施加
//! 超时保护与取消停机监听，防止远端黑洞导致协程泄漏或关闭标签时无法及时退出；
//! 按需挂载 RDPSND、CLIPRDR 与 DisplayControl 通道。

use crate::audio::TransomAudioBackend;
use crate::clipboard::TransomCliprdrBackend;
use crate::error::RdpError;
use crate::session::channel::{RdpConnectionInfo, RdpOutput};
use crate::session::gfx::{
    ParallelProgressiveTileExecutor, TransomGfxHandler, egfx_extended_capabilities,
};
use crate::session::redirect::{MAX_REDIRECTIONS, RedirectTarget};
use crate::settings::{SessionConfig, TlsCertVerifier, TlsCertificateInfo, TlsVerifyOutcome};
use crate::transport::connect_stream;
use ironrdp_connector::{
    ClientConnector, ClientConnectorState, ConnectionOutcome, ConnectionResult, ServerName,
};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::GraphicsPipelineClient;
use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use ironrdp_tokio::{TokioFramed, connect_begin, connect_finalize, mark_as_upgraded};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};

/// 单步握手与安全协商超时限制（秒）。
const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 15;

/// 统一的流对象擦除抽象。
pub type ErasedStream = Box<dyn AsyncReadWrite + Unpin + Send + Sync>;

/// 读写异步特型组合。
pub trait AsyncReadWrite: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> AsyncReadWrite for T {}

/// 已建立并就绪的 RDP 会话握手上下文。
pub struct EstablishedConnection {
    pub framed: TokioFramed<ErasedStream>,
    pub result: ConnectionResult,
    pub audio_muted: Arc<AtomicBool>,
    pub scale_factor_percent: u32,
    pub peer_addr: Option<SocketAddr>,
    pub initial_rtt_ms: Option<u32>,
    pub connection_info: RdpConnectionInfo,
}

/// 执行完整的 RDP 连接与认证序列（支持最多 [`MAX_REDIRECTIONS`] 次服务端重定向与 RDSTLS）。
///
/// # Errors
/// 拨号失败、握手超时、TLS 升级异常、NLA 认证失败或收到取消停机信号时返回对应 [`RdpError`]。
pub async fn establish_connection(
    config: &SessionConfig,
    events_tx: &mpsc::Sender<RdpOutput>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<EstablishedConnection, RdpError> {
    let mut redirect: Option<RedirectTarget> = None;
    for hop in 0..=MAX_REDIRECTIONS {
        let mut attempt_config = config.clone();
        let (dial_host, dial_port) = if let Some(ref target) = redirect {
            attempt_config.host = target.host.clone();
            attempt_config.connect_endpoint = None;
            if let Some(ref user) = target.username {
                attempt_config.username = user.clone();
            }
            if let Some(ref domain) = target.domain {
                attempt_config.domain = Some(domain.clone());
            }
            (target.host.as_str(), config.port)
        } else {
            config
                .connect_endpoint
                .as_ref()
                .map_or((config.host.as_str(), config.port), |(h, p)| {
                    (h.as_str(), *p)
                })
        };

        let dial_started = std::time::Instant::now();
        let stream = connect_stream(dial_host, dial_port, shutdown_rx).await?;
        let initial_rtt_ms = u32::try_from(dial_started.elapsed().as_millis()).ok();
        let peer_addr = stream.peer_addr().ok();
        let local_addr = stream.local_addr().map_err(|e| RdpError::Network {
            address: attempt_config.host.clone(),
            source: e,
        })?;

        let audio_muted = Arc::new(AtomicBool::new(!attempt_config.audio));
        let mut framed: TokioFramed<ErasedStream> = TokioFramed::new(Box::new(stream));
        let mut connector = build_client_connector(
            &attempt_config,
            local_addr,
            audio_muted.clone(),
            events_tx.clone(),
            redirect.take(),
        )?;

        let should_upgrade = run_stage(
            "connect_begin 握手初始化",
            shutdown_rx,
            connect_begin(&mut framed, &mut connector),
        )
        .await?
        .map_err(|e| RdpError::Protocol {
            stage: "connect_begin 握手初始化",
            detail: format!("{e} ({e:?})"),
        })?;

        let (mut framed, server_public_key) = upgrade_transport_if_needed(
            framed,
            &connector,
            &attempt_config.host,
            attempt_config.port,
            attempt_config.cert_verifier.as_ref(),
            shutdown_rx,
        )
        .await?;
        let outcome = finalize_authentication(
            should_upgrade,
            connector,
            &mut framed,
            &attempt_config,
            server_public_key,
            shutdown_rx,
        )
        .await?;

        match outcome {
            ConnectionOutcome::Connected(result) => {
                let connection_info = RdpConnectionInfo {
                    server_rdp_version: result.server_rdp_version.0,
                    base_rtt_ms: result.network_characteristics.and_then(|n| n.base_rtt_ms),
                    average_rtt_ms: result.network_characteristics.map(|n| n.average_rtt_ms),
                    bandwidth_kbps: result
                        .network_characteristics
                        .and_then(|n| n.bandwidth_kbps),
                };
                log::info!(
                    "RDP 连接协商完成，服务端 RDP 版本: 0x{:08X}，支持输出抑制: {}",
                    connection_info.server_rdp_version,
                    result.suppress_output_support
                );
                if result.network_characteristics.is_some() {
                    log::info!(
                        "RDP 建连网络特征，基础 RTT: {:?} ms，平均 RTT: {:?} ms，带宽: {:?} kbps",
                        connection_info.base_rtt_ms,
                        connection_info.average_rtt_ms,
                        connection_info.bandwidth_kbps
                    );
                }
                return Ok(EstablishedConnection {
                    framed,
                    result,
                    audio_muted,
                    scale_factor_percent: config.scale_factor_percent,
                    peer_addr,
                    initial_rtt_ms,
                    connection_info,
                });
            }
            ConnectionOutcome::Redirected(pdu) => {
                if hop >= MAX_REDIRECTIONS {
                    return Err(RdpError::Protocol {
                        stage: "服务端重定向",
                        detail: format!("连续重定向超过上限（{MAX_REDIRECTIONS} 次）"),
                    });
                }
                let target = RedirectTarget::from_pdu(&pdu)?;
                log::info!(
                    "收到 RDP 服务端重定向请求，正在重连至目标主机: {}（会话 {}，RDSTLS: {}）",
                    target.host,
                    target.session_id,
                    target.rdstls_guid.is_some()
                );
                redirect = Some(target);
            }
        }
    }

    Err(RdpError::Protocol {
        stage: "服务端重定向",
        detail: "重定向循环意外结束".to_string(),
    })
}

/// 按协商结果决定是否执行 TLS 升级（标准 RDP 安全模式跳过 TLS）。
async fn upgrade_transport_if_needed(
    framed: TokioFramed<ErasedStream>,
    connector: &ClientConnector,
    host: &str,
    port: u16,
    cert_verifier: Option<&TlsCertVerifier>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(TokioFramed<ErasedStream>, Vec<u8>), RdpError> {
    let needs_tls = matches!(
        connector.state,
        ClientConnectorState::EnhancedSecurityUpgrade { selected_protocol }
            if !selected_protocol.is_empty()
    );
    if !needs_tls {
        return Ok((framed, Vec::new()));
    }

    let (initial_stream, leftover) = framed.into_inner();
    let (tls_stream, public_key) =
        perform_tls_upgrade(initial_stream, host, port, cert_verifier, shutdown_rx).await?;
    let erased: ErasedStream = Box::new(tls_stream);
    Ok((TokioFramed::new_with_leftover(erased, leftover), public_key))
}

/// 驱动 CredSSP / NLA 身份认证与通道最终确认。
async fn finalize_authentication(
    should_upgrade: ironrdp_tokio::ShouldUpgrade,
    mut connector: ClientConnector,
    framed: &mut TokioFramed<ErasedStream>,
    config: &SessionConfig,
    server_public_key: Vec<u8>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<ConnectionOutcome, RdpError> {
    let upgraded = mark_as_upgraded(should_upgrade, &mut connector);
    let mut network_client = ReqwestNetworkClient::new();

    run_stage(
        "connect_finalize 身份认证与通道确认",
        shutdown_rx,
        connect_finalize(
            upgraded,
            connector,
            framed,
            &mut network_client,
            ServerName::new(&config.host),
            server_public_key,
            None,
        ),
    )
    .await?
    .map_err(|e| RdpError::Authentication {
        username: config.username.clone(),
        message: e.to_string(),
    })
}

/// 为异步握手步骤统一施加超时限制与取消信号监听。
async fn run_stage<T, F>(
    stage: &'static str,
    shutdown_rx: &mut watch::Receiver<bool>,
    fut: F,
) -> Result<T, RdpError>
where
    F: Future<Output = T>,
{
    if *shutdown_rx.borrow() {
        return Err(RdpError::ChannelClosed {
            channel: "RDP 会话停机信号",
        });
    }

    let timed = tokio::time::timeout(Duration::from_secs(DEFAULT_HANDSHAKE_TIMEOUT_SECS), fut);
    tokio::select! {
        _ = shutdown_rx.changed() => Err(RdpError::ChannelClosed {
            channel: "RDP 会话停机信号",
        }),
        res = timed => res.map_err(|_| RdpError::Timeout {
            stage,
            timeout_secs: DEFAULT_HANDSHAKE_TIMEOUT_SECS,
        }),
    }
}

/// 构建包含能力标志与按需挂载通道的客户端连接器。
fn build_client_connector(
    config: &SessionConfig,
    local_addr: SocketAddr,
    audio_muted: Arc<AtomicBool>,
    events_tx: mpsc::Sender<RdpOutput>,
    redirect: Option<RedirectTarget>,
) -> Result<ClientConnector, RdpError> {
    let rdp_config = config.to_ironrdp_config();
    let is_rdstls_redirect = redirect
        .as_ref()
        .is_some_and(|target| target.rdstls_guid.is_some());
    let mut connector = ClientConnector::new(rdp_config, local_addr);

    if config.audio {
        let backend = TransomAudioBackend::new(audio_muted);
        connector =
            connector.with_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(Box::new(backend)));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(ref shared_dir) = config.shared_dir {
        let dir_trimmed = shared_dir.trim();
        if !dir_trimmed.is_empty() && std::path::Path::new(dir_trimmed).is_dir() {
            // [MS-RDPEFS] 要求服务端下发 RDPDR 包前客户端必须同时通告 rdpsnd 通道
            if !config.audio {
                let silent_audio = TransomAudioBackend::new(Arc::new(AtomicBool::new(true)));
                connector = connector.with_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(
                    Box::new(silent_audio),
                ));
            }
            let rdpdr_backend =
                ironrdp_rdpdr_native::backend::NixRdpdrBackend::new(dir_trimmed.to_string());
            let drive_name = std::path::Path::new(dir_trimmed)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("TransomShare")
                .to_string();
            let rdpdr = ironrdp_rdpdr::Rdpdr::new(Box::new(rdpdr_backend), "Transom".to_string())
                .with_drives(Some(vec![(1, drive_name)]));
            connector = connector.with_static_channel(rdpdr);
            log::info!("已挂载 RDPDR 本地共享目录通道: {dir_trimmed}");
        } else if !dir_trimmed.is_empty() {
            log::warn!("配置的 RDP 共享目录不存在或不可访问，已跳过挂载: {dir_trimmed}");
        }
    }

    if config.clipboard {
        let backend = TransomCliprdrBackend::new(events_tx);
        connector = connector.with_static_channel(ironrdp_cliprdr::Cliprdr::new(Box::new(backend)));
    }

    let graphics_pipeline =
        GraphicsPipelineClient::new(Box::new(TransomGfxHandler::default()), None)
            .with_progressive_tile_executor(Box::new(ParallelProgressiveTileExecutor::new()))
            .with_extended_capabilities(egfx_extended_capabilities());
    let mut drdynvc = DrdynvcClient::new().with_dynamic_channel(graphics_pipeline);
    if config.dynamic_resolution {
        drdynvc = drdynvc.with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())));
    }

    if let Some(target) = redirect {
        connector = target.apply_to_connector(connector);
    }

    if !is_rdstls_redirect && config.remote_guard {
        connector = connector
            .with_remote_guard(drdynvc)
            .map_err(|e| RdpError::Protocol {
                stage: "启用 Remote Credential Guard",
                detail: e.to_string(),
            })?;
    } else {
        connector = connector.with_static_channel(drdynvc);
        if !is_rdstls_redirect && config.restricted_admin {
            connector = connector
                .with_restricted_admin()
                .map_err(|e| RdpError::Protocol {
                    stage: "启用受限管理模式",
                    detail: e.to_string(),
                })?;
        }
    }

    Ok(connector)
}

static INIT_CRYPTO_PROVIDER: std::sync::Once = std::sync::Once::new();

/// 确保进程级 rustls CryptoProvider 已安装（工作区同时存在 aws-lc-rs 与 ring 时必须显式指定）。
fn ensure_crypto_provider() {
    INIT_CRYPTO_PROVIDER.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        }
    });
}

/// 执行 TLS 通道升级、提取服务器公钥并校验 SHA-256 指纹。
async fn perform_tls_upgrade<S>(
    stream: S,
    host: &str,
    port: u16,
    cert_verifier: Option<&TlsCertVerifier>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(ironrdp_tls::TlsStream<S>, Vec<u8>), RdpError>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + Sync + 'static,
{
    ensure_crypto_provider();
    let (tls_stream, certificate) = run_stage(
        "TLS 安全握手升级",
        shutdown_rx,
        ironrdp_tls::upgrade(stream, host),
    )
    .await?
    .map_err(|e| RdpError::Tls {
        host: host.to_string(),
        message: e.to_string(),
    })?;

    let public_key = ironrdp_tls::extract_tls_server_public_key(&certificate)
        .ok_or_else(|| RdpError::Tls {
            host: host.to_string(),
            message: "未能从服务器 TLS 证书提取公钥".to_string(),
        })?
        .to_owned();

    let fingerprint = format_sha256_fingerprint(&public_key);
    log::info!("RDP TLS 安全通道升级完成，主机: {host}，公钥 SHA-256: {fingerprint}");

    if let Some(verifier) = cert_verifier {
        let info = TlsCertificateInfo {
            host: host.to_string(),
            sha256_fingerprint: fingerprint.clone(),
        };
        match verifier(&info) {
            TlsVerifyOutcome::Trusted => {}
            TlsVerifyOutcome::Mismatch {
                previous_fingerprint,
            } => {
                return Err(RdpError::TlsMismatch {
                    host: host.to_string(),
                    port,
                    previous_fingerprint,
                    current_fingerprint: fingerprint,
                });
            }
            TlsVerifyOutcome::Rejected(reason) => {
                return Err(RdpError::Tls {
                    host: host.to_string(),
                    message: format!("TLS 证书校验未通过: {reason}"),
                });
            }
        }
    }

    Ok((tls_stream, public_key))
}

fn format_sha256_fingerprint(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 3);
    for (idx, b) in digest.iter().enumerate() {
        if idx > 0 {
            out.push(':');
        }
        let _ = write!(&mut out, "{b:02X}");
    }
    out
}
