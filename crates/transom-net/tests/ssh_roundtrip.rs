use russh::keys::{Algorithm, PrivateKey, key::safe_rng};
use russh::server::{self, Auth, Msg};
use russh::{Channel, ChannelId};
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use transom_core::{
    AuthMethod, ConnectionSecrets, HostKeyStatus, KnownHostsStore, SessionOptions, SshConnection,
    TerminalSize,
};
use transom_net::{PasswordPrompter, connect_ssh};
use transom_store::{DbHandle, SqliteKnownHostsStore};

struct TestServer;

impl server::Server for TestServer {
    type Handler = TestServer;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self::Handler {
        TestServer
    }
}

impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "tester" && password == "secret" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let _ = session.channel_success(channel);
        session.data(channel, b"READY\r\n".to_vec())?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let _ = session.channel_success(channel);
        let code = if data == b"fail" { 7 } else { 0 };
        session.data(channel, b"ok\n".to_vec())?;
        // 复现 OpenSSH 常见时序：先发 EOF，再发 ExitStatus，最后 Close。
        session.eof(channel)?;
        session.exit_status_request(channel, code)?;
        session.close(channel)?;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn password_auth_pty_and_tofu_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(SqliteKnownHostsStore::new(
        DbHandle::open(dir.path().join("known_hosts.db")).unwrap(),
    ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut server_config = server::Config::default();
    server_config.inactivity_timeout = None;
    server_config
        .keys
        .push(PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap());
    let server_config = Arc::new(server_config);

    let server_task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let handle = server::run_stream(server_config, socket, TestServer)
            .await
            .unwrap();
        let _ = handle.await;
    });

    let connection = SshConnection {
        host: "127.0.0.1".into(),
        port,
        username: "tester".into(),
        auth: AuthMethod::Password { save: false },
        options: SessionOptions {
            connect_timeout_secs: 5,
            keepalive_secs: 0,
            allow_keyboard_interactive: true,

            auto_reconnect: false,
            agent_forward: false,
            wol_mac: None,
            ..Default::default()
        },
        proxy_jump: None,
        protection: Default::default(),
    };

    let session = tokio::time::timeout(
        Duration::from_secs(8),
        connect_ssh(transom_net::SshConnectParams {
            connection: &connection,
            jumps: &[],
            size: TerminalSize::new(80, 24),
            credentials: ConnectionSecrets {
                password: Some(zeroize::Zeroizing::new("secret".to_string())),
                key_passphrase: None,
            },
            prompter: Arc::new(PasswordPrompter::new("secret")),
            known_hosts: known_hosts.clone(),
            proxy: transom_core::OutboundProxy::default(),
            allow_sha1_publickey_auth: true,
        }),
    )
    .await
    .expect("connect timed out")
    .expect("connect failed");

    let records = known_hosts.list().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].host, "127.0.0.1");
    assert_eq!(records[0].port, port);
    assert!(!records[0].fingerprint.is_empty());
    assert_eq!(
        known_hosts
            .check(
                "127.0.0.1",
                port,
                &transom_core::HostKeyInfo::new(
                    records[0].algorithm.clone(),
                    records[0].fingerprint.clone(),
                    records[0].public_key.clone(),
                ),
            )
            .unwrap(),
        HostKeyStatus::Match
    );

    let transom_net::SshSession { io, join, .. } = session;
    let control = io.control;
    let mut reader = io.reader;
    let mut writer = io.writer;

    let read_task = tokio::task::spawn_blocking(move || {
        let mut banner = [0u8; 7];
        reader.read_exact(&mut banner)?;
        let mut echo = [0u8; 6];
        reader.read_exact(&mut echo)?;
        Ok::<_, std::io::Error>((banner, echo))
    });

    let write_task = tokio::task::spawn_blocking(move || {
        writer.write_all(b"hello\n")?;
        Ok::<_, std::io::Error>(writer)
    });
    let writer = tokio::time::timeout(Duration::from_secs(5), write_task)
        .await
        .expect("write timed out")
        .unwrap()
        .unwrap();
    let (banner, echo) = tokio::time::timeout(Duration::from_secs(5), read_task)
        .await
        .expect("read timed out")
        .unwrap()
        .unwrap();
    assert_eq!(&banner, b"READY\r\n");
    assert_eq!(&echo, b"hello\n");

    drop(writer);
    let _ = control.close();
    let _ = tokio::time::timeout(Duration::from_secs(3), join).await;
    server_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_preserves_exit_status_when_eof_arrives_first() {
    let dir = tempfile::tempdir().unwrap();
    let known_hosts = Arc::new(SqliteKnownHostsStore::new(
        DbHandle::open(dir.path().join("known_hosts.db")).unwrap(),
    ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut server_config = server::Config::default();
    server_config.inactivity_timeout = None;
    server_config
        .keys
        .push(PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap());
    let server_config = Arc::new(server_config);

    let server_task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let handle = server::run_stream(server_config, socket, TestServer)
            .await
            .unwrap();
        let _ = handle.await;
    });

    let connection = SshConnection {
        host: "127.0.0.1".into(),
        port,
        username: "tester".into(),
        auth: AuthMethod::Password { save: false },
        options: SessionOptions {
            connect_timeout_secs: 5,
            keepalive_secs: 0,
            allow_keyboard_interactive: true,
            auto_reconnect: false,
            agent_forward: false,
            wol_mac: None,
            ..Default::default()
        },
        proxy_jump: None,
        protection: Default::default(),
    };

    let session = tokio::time::timeout(
        Duration::from_secs(8),
        connect_ssh(transom_net::SshConnectParams {
            connection: &connection,
            jumps: &[],
            size: TerminalSize::new(80, 24),
            credentials: ConnectionSecrets {
                password: Some(zeroize::Zeroizing::new("secret".to_string())),
                key_passphrase: None,
            },
            prompter: Arc::new(PasswordPrompter::new("secret")),
            known_hosts,
            proxy: transom_core::OutboundProxy::default(),
            allow_sha1_publickey_auth: true,
        }),
    )
    .await
    .expect("connect timed out")
    .expect("connect failed");

    let transom_net::SshSession {
        io, remote, join, ..
    } = session;

    let captured_ok = remote.exec_command_capture("ok").await.expect("capture ok");
    assert_eq!(captured_ok.stdout, "ok\n");
    assert_eq!(captured_ok.exit_status, Some(0));

    let captured_fail = remote
        .exec_command_capture("fail")
        .await
        .expect("capture fail");
    assert_eq!(captured_fail.stdout, "ok\n");
    assert_eq!(captured_fail.exit_status, Some(7));

    let mut streamed = String::new();
    let stream_ok = remote
        .exec_command_stream(
            "ok",
            Duration::from_secs(5),
            tokio_util::sync::CancellationToken::new(),
            |chunk, is_err| {
                if !is_err {
                    streamed.push_str(chunk);
                }
            },
        )
        .await
        .expect("stream ok");
    assert_eq!(streamed, "ok\n");
    assert_eq!(stream_ok.exit_status, Some(0));

    let stream_fail = remote
        .exec_command_stream(
            "fail",
            Duration::from_secs(5),
            tokio_util::sync::CancellationToken::new(),
            |_, _| {},
        )
        .await
        .expect("stream fail");
    assert_eq!(stream_fail.exit_status, Some(7));

    let _ = io.control.close();
    let _ = tokio::time::timeout(Duration::from_secs(3), join).await;
    server_task.abort();
}
