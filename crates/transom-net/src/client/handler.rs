//! russh 客户端回调事件处理器与底层传输抽象。

use crate::auth::AuthPrompter;
use crate::client::session::RemoteForwardTarget;
use crate::error::NetError;
use parking_lot::Mutex;
use russh::Channel;
use russh::ChannelOpenFailure;
use russh::client::{self, Msg, RekeyServerKey};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use transom_core::{AppError, ErrorCode, HostKeyInfo, HostKeyStatus, KnownHostsStore};

/// 传输流抽象：直连 TCP、跳板机通道与出站代理收敛到同一类型。
///
/// 为什么需要它：`russh::client::connect_stream` 只要求 `AsyncRead + AsyncWrite +
/// Send + Unpin + 'static`，用 trait object 把"这一跳的字节从哪来"从握手逻辑里
/// 解耦，裸 TCP 与隧道通道可以走同一段握手/认证代码。
pub(crate) trait AsyncStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncStream for T {}

#[derive(Debug)]
pub struct ClientError(pub AppError);

/// 远端转发建立到目标主机的 TCP 连接的最长等待时间。
///
/// 转发目标通常是内网邻近服务，正常连接远快于该上限；取 30 秒是为
/// 跨机房高延迟链路留余量，同时兜住"对端不可达导致任务永久泄漏"。
pub(crate) const FORWARD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// 单会话远端转发的最大并发通道数。
///
/// 服务端可以按任意速率发起 forwarded-tcpip 通道；不设上限时，一个被暴露
/// 到公网的远端监听就能把本地 TCP 连接与任务表打满。超限直接拒绝，让服务端
/// 侧看到明确的失败而不是本地资源耗尽。
pub(crate) const REMOTE_FORWARD_LIMIT: usize = 64;

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::error::Error for ClientError {}

impl From<russh::Error> for ClientError {
    fn from(error: russh::Error) -> Self {
        Self(AppError::with_detail(
            ErrorCode::Protocol,
            error.to_string(),
        ))
    }
}

impl From<AppError> for ClientError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}

/// 远端端口转发连接的后台任务追踪器。
///
/// 记录处于活动中的端口转发协程 Handle，支持按远端端口定向中止，
/// 以及在会话断开、取消转发或客户端退场时收割在途的转发任务，彻底消除脱缰孤儿协程。
#[derive(Clone, Default)]
pub(crate) struct RemoteForwardTasks {
    tasks: Arc<Mutex<HashMap<u16, Vec<JoinHandle<()>>>>>,
}

impl RemoteForwardTasks {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 登记指定远端端口新派生的转发任务句柄，并清理该端口已结束的历史任务。
    ///
    /// `port = 0` 是 SSH Agent 转发的保留哨兵：它没有监听端口，但同属会话级
    /// 后台通道，需要参与 `abort_all` 的统一收割。
    pub(crate) fn track(&self, port: u16, handle: JoinHandle<()>) {
        let mut lock = self.tasks.lock();
        let list = lock.entry(port).or_default();
        list.retain(|h| !h.is_finished());
        list.push(handle);
    }

    /// 取消并收割特定远端转发端口的所有活动中任务。
    pub(crate) fn abort_port(&self, port: u16) {
        if let Some(handles) = self.tasks.lock().remove(&port) {
            for handle in handles {
                handle.abort();
            }
        }
    }

    /// 取消并收割所有远端转发端口的所有活动中任务。
    pub(crate) fn abort_all(&self) {
        for (_, handles) in self.tasks.lock().drain() {
            for handle in handles {
                handle.abort();
            }
        }
    }

    /// 统计当前在途的活动中任务总数（供测试与诊断）。
    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.tasks
            .lock()
            .values()
            .map(|list| list.iter().filter(|h| !h.is_finished()).count())
            .sum()
    }
}

pub(crate) struct ClientHandler {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) known_hosts: Arc<dyn KnownHostsStore>,
    pub(crate) remote_forwards: Arc<Mutex<HashMap<u16, RemoteForwardTarget>>>,
    /// 远端转发在途异步任务追踪器，消除脱缰孤儿任务。
    pub(crate) forward_tasks: RemoteForwardTasks,
    /// 远端转发通道准入：服务端开通道前先取许可，超限直接拒绝。
    pub(crate) remote_forward_slots: Arc<Semaphore>,
    /// TOFU 指纹确认走认证提示通道，与凭据索取共用同一条 UI 往返链路。
    pub(crate) prompter: Arc<dyn AuthPrompter>,
    /// 是否允许 SSH Agent 代理转发。
    pub(crate) enable_agent_forward: bool,
}

impl client::Handler for ClientHandler {
    type Error = ClientError;

    async fn check_server_key(
        &mut self,
        server_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_key.public_key();
        let fingerprint = public_key.fingerprint(HashAlg::Sha256).to_string();
        let key_type = format!("{:?}", public_key.algorithm());
        let info = HostKeyInfo::new(
            key_type.clone(),
            fingerprint.clone(),
            public_key.to_openssh().ok(),
        );

        match self.known_hosts.check(&self.host, self.port, &info)? {
            HostKeyStatus::Match => Ok(true),
            HostKeyStatus::Unknown => {
                // TOFU：首次连接必须由用户确认指纹后才记录信任，杜绝首连
                // 被 MITM 无感通过；无界面提示器按自身策略自动放行或失败。
                let accepted = self
                    .prompter
                    .confirm_host_key(&self.host, self.port, &key_type, &fingerprint)
                    .await
                    .map_err(ClientError)?;
                if !accepted {
                    return Err(ClientError(AppError::with_detail(
                        ErrorCode::HostKeyUnknown,
                        format!(
                            "用户拒绝了 {}:{} 的主机密钥指纹 {fingerprint}",
                            self.host, self.port
                        ),
                    )));
                }
                self.known_hosts.record(&self.host, self.port, &info)?;
                log::info!(
                    "用户确认后记录新主机密钥，主机: {}，端口: {}，指纹: {fingerprint}",
                    self.host,
                    self.port
                );
                Ok(true)
            }
            HostKeyStatus::Mismatch {
                previous_fingerprint,
            } => Err(ClientError(
                NetError::HostKey {
                    host: self.host.clone(),
                    port: self.port,
                    reason: format!(
                        "主机密钥与已记录指纹不一致，原指纹: {previous_fingerprint}，当前指纹: {fingerprint}"
                    ),
                }
                .into(),
            )),
        }
    }

    async fn check_server_key_rekey(
        &mut self,
        server_key: RekeyServerKey<'_>,
    ) -> Result<bool, Self::Error> {
        let unchanged = server_key.presented == server_key.previous;
        if unchanged {
            log::debug!(
                "SSH 会话重密钥完成，服务器主机密钥保持不变，主机: {}，端口: {}",
                self.host,
                self.port
            );
        } else {
            let previous = server_key
                .previous
                .public_key()
                .fingerprint(HashAlg::Sha256)
                .to_string();
            let presented = server_key
                .presented
                .public_key()
                .fingerprint(HashAlg::Sha256)
                .to_string();
            log::warn!(
                "SSH 重密钥期间服务器主机密钥发生变化，已拒绝连接，主机: {}，端口: {}，原指纹: {}，新指纹: {}",
                self.host,
                self.port,
                previous,
                presented
            );
        }
        Ok(unchanged)
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let listen_port = connected_port as u16;
        let target = self.remote_forwards.lock().get(&listen_port).cloned();
        let Some(RemoteForwardTarget { host, port, meter }) = target else {
            log::warn!("收到未登记端口的远端转发请求，已拒绝，远端端口: {listen_port}");
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        };
        let Ok(permit) = Arc::clone(&self.remote_forward_slots).try_acquire_owned() else {
            log::warn!(
                "远端转发通道数已达上限，拒绝新通道，远端端口: {listen_port}，上限: {REMOTE_FORWARD_LIMIT}"
            );
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        };
        reply.accept().await;
        let mut stream = channel.into_stream();
        let forward_task = tokio::spawn(async move {
            // 许可随任务存活：任务结束（含连接失败）即释放，不占住后续通道。
            let _permit = permit;
            // 转发目标是任意外部地址：对端不可达或防火墙静默丢包时 connect 会
            // 无限挂起，任务与通道随之泄漏。只给连接阶段设限，建立后的双向
            // 转发不设限——长空闲本身就是隧道的正常形态。
            let connect = TcpStream::connect((host.as_str(), port));
            match tokio::time::timeout(FORWARD_CONNECT_TIMEOUT, connect).await {
                Ok(Ok(tcp)) => {
                    log::debug!(
                        "远端转发通道已连接到本地目标，远端监听端口: {listen_port}，本地目标: {host}:{port}"
                    );
                    // 计入本条转发隧道的实时流量：双向字节与连接数随任务累计。
                    tcp.set_nodelay(true).ok();
                    meter.add_connection();
                    crate::forward::relay_counted(tcp, stream, &meter).await;
                }
                Ok(Err(error)) => {
                    log::warn!(
                        "远端转发连接本地目标失败，远端监听端口: {listen_port}，本地目标: {host}:{port}，原因: {error}"
                    );
                    let _ = stream.shutdown().await;
                }
                Err(_) => {
                    log::warn!(
                        "远端转发连接本地目标超时，远端监听端口: {listen_port}，本地目标: {host}:{port}"
                    );
                    let _ = stream.shutdown().await;
                }
            }
        });
        self.forward_tasks.track(listen_port, forward_task);
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if !self.enable_agent_forward {
            log::warn!("收到远端 SSH Agent 转发请求，但本会话未启用 agent_forward，已拒绝");
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }

        let Ok(permit) = Arc::clone(&self.remote_forward_slots).try_acquire_owned() else {
            log::warn!("远端通道数已达上限，拒绝 SSH Agent 转发通道");
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        };

        reply.accept().await;
        let mut channel_stream = channel.into_stream();

        // Agent 转发与远端端口转发同属会话级后台通道：登记到同一追踪器
        // （端口 0 为保留哨兵），会话关闭时 abort_all 一并收割，不留孤儿任务。
        let forward_task = tokio::spawn(async move {
            let _permit = permit;
            match crate::agent::connect_agent_stream().await {
                Ok(mut local_stream) => {
                    log::debug!("SSH Agent 转发通道已建立并桥接至本地 Agent");
                    let _ =
                        tokio::io::copy_bidirectional(&mut local_stream, &mut channel_stream).await;
                }
                Err(err) => {
                    log::warn!("连接本地 SSH Agent 失败，转发通道已关闭，原因: {err}");
                    let _ = channel_stream.shutdown().await;
                }
            }
        });
        self.forward_tasks.track(0, forward_task);

        Ok(())
    }
}
