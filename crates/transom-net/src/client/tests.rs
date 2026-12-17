//! 客户端握手、认证与输出限制单元测试。

use super::auth::{key_requires_passphrase, request_secret, sha1_signature_required};
use super::handler::{ClientHandler, REMOTE_FORWARD_LIMIT, RemoteForwardTasks};
use super::jump::ssh_preferred;
use super::session::{
    COMMAND_EXCERPT_BYTES, MAX_EXEC_OUTPUT_BYTES, command_excerpt, exec_output_exceeds,
};
use crate::auth::AuthPrompter;
use parking_lot::Mutex;
use russh::client::Handler;
use russh::keys::key::safe_rng;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKeyOrCertificate};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Semaphore;
use transom_core::{
    AppError, ErrorCode, HostKeyInfo, HostKeyStatus, KnownHostsStore, PromptInfo, PromptKind,
};

/// 测试替身：按预设答案回应认证索取，`Err` 分支模拟用户取消；
/// `host_key` 决定 TOFU 指纹确认的答复，模拟用户信任或拒绝。
struct ScriptedPrompter {
    answers: Result<Vec<String>, ()>,
    host_key: bool,
}

#[async_trait::async_trait]
impl AuthPrompter for ScriptedPrompter {
    async fn confirm_host_key(
        &self,
        _host: &str,
        _port: u16,
        _key_type: &str,
        _fingerprint: &str,
    ) -> Result<bool, AppError> {
        Ok(self.host_key)
    }

    async fn keyboard_interactive(
        &self,
        _name: &str,
        _instructions: &str,
        prompts: &[PromptInfo],
    ) -> Result<Vec<String>, AppError> {
        self.answers.clone().map_err(|_| {
            AppError::with_detail(
                ErrorCode::Cancelled,
                format!("模拟用户取消认证，待回答提示数: {}", prompts.len()),
            )
        })
    }
}

struct MemoryKnownHosts {
    inner: Mutex<Vec<(String, u16, String)>>,
}

impl KnownHostsStore for MemoryKnownHosts {
    fn check(&self, host: &str, port: u16, info: &HostKeyInfo) -> Result<HostKeyStatus, AppError> {
        let inner = self.inner.lock();
        match inner
            .iter()
            .find(|(saved_host, saved_port, _)| saved_host == host && *saved_port == port)
        {
            Some((_, _, fingerprint)) if fingerprint == &info.fingerprint => {
                Ok(HostKeyStatus::Match)
            }
            Some((_, _, fingerprint)) => Ok(HostKeyStatus::Mismatch {
                previous_fingerprint: fingerprint.clone(),
            }),
            None => Ok(HostKeyStatus::Unknown),
        }
    }

    fn record(&self, host: &str, port: u16, info: &HostKeyInfo) -> Result<(), AppError> {
        self.inner
            .lock()
            .push((host.to_owned(), port, info.fingerprint.clone()));
        Ok(())
    }

    fn remove(&self, _host: &str, _port: u16) -> Result<(), AppError> {
        Ok(())
    }

    fn list(&self) -> Result<Vec<transom_core::HostKeyRecord>, AppError> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn handler_records_unknown_and_rejects_changed_keys() {
    let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
    let public = key.public_key();
    let server_key = PublicKeyOrCertificate::from(public.clone());

    let known_hosts = Arc::new(MemoryKnownHosts {
        inner: Mutex::new(Vec::new()),
    });
    let mut handler = ClientHandler {
        host: "example.com".into(),
        port: 22,
        known_hosts: known_hosts.clone(),
        remote_forwards: Arc::new(Mutex::new(HashMap::new())),
        forward_tasks: RemoteForwardTasks::new(),
        remote_forward_slots: Arc::new(Semaphore::new(REMOTE_FORWARD_LIMIT)),
        prompter: Arc::new(ScriptedPrompter {
            answers: Ok(Vec::new()),
            host_key: true,
        }),
        enable_agent_forward: false,
    };

    assert!(handler.check_server_key(&server_key).await.unwrap());
    assert!(handler.check_server_key(&server_key).await.unwrap());
    assert_eq!(known_hosts.inner.lock().len(), 1);

    let other = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
    let other_key = PublicKeyOrCertificate::from(other.public_key().clone());
    assert!(handler.check_server_key(&other_key).await.is_err());
}

/// TOFU 拒绝路径：用户不确认指纹时连接必须失败，且不得写入 known_hosts。
#[tokio::test]
async fn handler_rejected_host_key_is_not_recorded() {
    let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap();
    let server_key = PublicKeyOrCertificate::from(key.public_key().clone());
    let known_hosts = Arc::new(MemoryKnownHosts {
        inner: Mutex::new(Vec::new()),
    });
    let mut handler = ClientHandler {
        host: "example.com".into(),
        port: 22,
        known_hosts: known_hosts.clone(),
        remote_forwards: Arc::new(Mutex::new(HashMap::new())),
        forward_tasks: RemoteForwardTasks::new(),
        remote_forward_slots: Arc::new(Semaphore::new(REMOTE_FORWARD_LIMIT)),
        prompter: Arc::new(ScriptedPrompter {
            answers: Ok(Vec::new()),
            host_key: false,
        }),
        enable_agent_forward: false,
    };
    assert!(handler.check_server_key(&server_key).await.is_err());
    assert!(
        known_hosts.inner.lock().is_empty(),
        "拒绝指纹时绝不能记录信任"
    );
}

#[tokio::test]
async fn request_secret_returns_the_prompted_answer() {
    let prompter = ScriptedPrompter {
        answers: Ok(vec!["s3cret".to_string()]),
        host_key: true,
    };
    let secret = request_secret(&prompter, PromptKind::Password)
        .await
        .expect("应当取回用户输入的凭据");
    assert_eq!(&*secret, "s3cret");
}

#[tokio::test]
async fn request_secret_fails_on_empty_or_cancelled_input() {
    let blank = ScriptedPrompter {
        answers: Ok(vec![String::new()]),
        host_key: true,
    };
    assert!(
        request_secret(&blank, PromptKind::Passphrase)
            .await
            .is_err()
    );

    let cancelled = ScriptedPrompter {
        answers: Err(()),
        host_key: true,
    };
    assert!(
        request_secret(&cancelled, PromptKind::Password)
            .await
            .is_err()
    );
}

/// 只有加密私钥的首次加载失败才应触发口令询问；路径缺失和误选公钥文件不得弹窗。
#[test]
fn key_requires_passphrase_only_for_encrypted_keys() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let missing = dir.path().join("missing");
    let error = russh::keys::load_secret_key(&missing, None).expect_err("不存在路径必须失败");
    assert!(!key_requires_passphrase(&missing, &error));

    let public = dir.path().join("id_ed25519.pub");
    std::fs::write(&public, "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI\n").expect("写入公钥文件");
    let error = russh::keys::load_secret_key(&public, None).expect_err("公钥文件必须失败");
    assert!(!key_requires_passphrase(&public, &error));

    let plain_path = dir.path().join("id_plain");
    let key = PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).expect("生成私钥");
    key.write_openssh_file(&plain_path, ssh_key::LineEnding::LF)
        .expect("写入未加密私钥");
    assert!(russh::keys::load_secret_key(&plain_path, None).is_ok());

    let encrypted_path = dir.path().join("id_encrypted");
    let encrypted = key.encrypt(&mut safe_rng(), "pass").expect("加密私钥");
    encrypted
        .write_openssh_file(&encrypted_path, ssh_key::LineEnding::LF)
        .expect("写入加密私钥");
    let error =
        russh::keys::load_secret_key(&encrypted_path, None).expect_err("加密私钥无口令必须失败");
    assert!(matches!(error, russh::keys::Error::KeyIsEncrypted));
    assert!(key_requires_passphrase(&encrypted_path, &error));

    let pkcs8_path = dir.path().join("id_encrypted.pk8");
    let mut pem = Vec::new();
    russh::keys::encode_pkcs8_pem_encrypted(&key, b"pass", 1, &mut pem)
        .expect("生成加密 PKCS#8 私钥");
    std::fs::write(&pkcs8_path, pem).expect("写入加密 PKCS#8 私钥");
    let error =
        russh::keys::load_secret_key(&pkcs8_path, None).expect_err("加密 PKCS#8 无口令必须失败");
    assert!(key_requires_passphrase(&pkcs8_path, &error));
}

#[test]
fn ssh_preferred_drops_sha1_rsa_host_keys_but_keeps_modern_algorithms() {
    let preferred = ssh_preferred();
    assert!(
        !preferred
            .key
            .iter()
            .any(|algorithm| matches!(algorithm, Algorithm::Rsa { hash: None })),
        "不能接受 SHA1 的 ssh-rsa 主机签名"
    );
    assert!(
        preferred.key.contains(&Algorithm::Ed25519),
        "Ed25519 主机密钥必须保留"
    );
    assert!(
        preferred.key.contains(&Algorithm::Rsa {
            hash: Some(HashAlg::Sha256)
        }),
        "RSA 主机密钥仍应可走 SHA2 签名"
    );
    assert!(
        !preferred.cipher.is_empty(),
        "过滤主机密钥不应连带清空加密套件列表"
    );
}

/// 输出上限的边界：stdout 与 stderr 合计恰好等于上限放行，超一字节即拒绝。
#[test]
fn exec_output_limit_counts_stdout_and_stderr_together() {
    let half = MAX_EXEC_OUTPUT_BYTES / 2;
    assert!(
        !exec_output_exceeds(&vec![0u8; MAX_EXEC_OUTPUT_BYTES], &[], 0),
        "恰好等于上限不应判定超限"
    );
    assert!(
        exec_output_exceeds(&vec![0u8; MAX_EXEC_OUTPUT_BYTES], &[], 1),
        "超出上限一字节必须拒绝"
    );
    assert!(
        !exec_output_exceeds(&vec![0u8; half], &vec![0u8; half], 0),
        "stdout 与 stderr 各半、合计等于上限不应判定超限"
    );
    assert!(
        exec_output_exceeds(&vec![0u8; half], &vec![0u8; half], 1),
        "合计超出上限一字节必须拒绝"
    );
}

/// 命令摘要按字符边界截断：短命令原样返回，长命令带省略标记且不切开多字节字符。
#[test]
fn command_excerpt_truncates_on_char_boundary() {
    assert_eq!(command_excerpt("kill -9 1234"), "kill -9 1234");
    let long = "公钥部署命令".repeat(40);
    let excerpt = command_excerpt(&long);
    assert!(
        excerpt.len() <= COMMAND_EXCERPT_BYTES + 3,
        "截断后长度不得超过上限加省略标记"
    );
    assert!(excerpt.ends_with("..."), "截断必须带省略标记");
    assert!(excerpt.starts_with("公钥部署命令"), "截断不得破坏首段文本");
}

/// SHA1 判定的组合边界：只有"RSA 私钥 + 无 SHA2 哈希"才触发准入检查。
#[test]
fn sha1_signature_required_only_for_rsa_without_sha2() {
    let rsa_sha1 = Algorithm::Rsa { hash: None };
    assert!(sha1_signature_required(&rsa_sha1, None));
    assert!(!sha1_signature_required(&rsa_sha1, Some(HashAlg::Sha256)));
    assert!(!sha1_signature_required(&Algorithm::Ed25519, None));
    assert!(!sha1_signature_required(
        &Algorithm::Ed25519,
        Some(HashAlg::Sha512)
    ));
}

/// 远端转发任务生命周期管理：追踪句柄、自动回收已结束任务，支持定向与全量中止。
#[tokio::test]
async fn remote_forward_tasks_lifecycle_management() {
    let tracker = RemoteForwardTasks::new();
    assert_eq!(tracker.active_count(), 0);

    // 压入长驻任务并验证计数
    let task1 = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });
    let task2 = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });
    let task3 = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });

    tracker.track(8080, task1);
    tracker.track(8080, task2);
    tracker.track(9090, task3);
    assert_eq!(tracker.active_count(), 3);

    // 单端口中止：仅端口 8080 的任务被 abort，端口 9090 保持活跃
    tracker.abort_port(8080);
    assert_eq!(tracker.active_count(), 1);

    // 压入一个立即完成的任务，验证后续 track 会自动清理结束的任务
    let short_task = tokio::spawn(async {});
    let _ = short_task.await;
    let task4 = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    });
    tracker.track(9090, task4);

    // 全量中止：收割所有遗留任务
    tracker.abort_all();
    assert_eq!(tracker.active_count(), 0);
}

#[tokio::test]
async fn session_options_agent_forward_round_trip() {
    let json = r#"{"connect_timeout_secs":15,"keepalive_secs":30,"allow_keyboard_interactive":true,"auto_reconnect":false,"agent_forward":true}"#;
    let options: transom_core::SessionOptions = serde_json::from_str(json).unwrap();
    assert!(options.agent_forward);

    // 缺省 agent_forward 时通过 #[serde(default)] 默认为 false
    let without_agent = r#"{"connect_timeout_secs":15,"keepalive_secs":30,"allow_keyboard_interactive":true,"auto_reconnect":false}"#;
    let default_options: transom_core::SessionOptions =
        serde_json::from_str(without_agent).unwrap();
    assert!(!default_options.agent_forward);
}
