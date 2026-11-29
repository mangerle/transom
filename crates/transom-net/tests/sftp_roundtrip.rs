mod common;

use common::mock_sftp::TestServer;
use russh::keys::{Algorithm, PrivateKey, key::safe_rng};
use russh::server::{self, Server as _};
use std::sync::Arc;
use std::time::Duration;
use transom_core::{
    AuthMethod, ChecksumAlgorithm, ConnectionSecrets, DirDiffStatus, SessionOptions, SshConnection,
    TerminalSize, TransferFilter, TransferStart, VerifyOptions,
};
use transom_net::{PasswordPrompter, SftpClient, SshSession, connect_ssh};
use transom_store::{DbHandle, SqliteKnownHostsStore};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sftp_list_upload_download_and_mutations() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("seed.txt"), b"seed").unwrap();
    let known_hosts =
        Arc::new(SqliteKnownHostsStore::new(
            DbHandle::open(dir.path().join("known_hosts.db")).unwrap(),
        ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut server_config = server::Config {
        inactivity_timeout: None,
        ..Default::default()
    };
    server_config
        .keys
        .push(PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap());
    let server_config = Arc::new(server_config);
    let server_root = Arc::new(dir.path().to_path_buf());
    let server_task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let handle = server::run_stream(
            server_config,
            socket,
            TestServer::new(server_root).new_client(None),
        )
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
            allow_keyboard_interactive: false,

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

    let SshSession {
        io, join, remote, ..
    } = session;
    let client = SftpClient::open(&remote).await.expect("open sftp");

    let (path, entries) = client.list("/").await.expect("list root");
    assert_eq!(path, "/");
    assert!(entries.iter().any(|entry| entry.name == "seed.txt"));

    let local = dir.path().join("local.txt");
    tokio::fs::write(&local, b"hello sftp").await.unwrap();
    set_modified(&local, 12_345);
    let transferred = client
        .upload(&local, "/uploaded.txt", |_, _| {})
        .await
        .expect("upload");
    assert_eq!(transferred, 10);
    assert_eq!(
        client
            .stat("/uploaded.txt")
            .await
            .expect("stat uploaded")
            .mtime,
        Some(12_345),
        "上传后应保留本地文件修改时间"
    );
    client
        .verify_file(&local, "/uploaded.txt")
        .await
        .expect("上传文件 SHA256 校验");
    client
        .verify_file_with_known_local(
            &local,
            "/uploaded.txt",
            Some("a3ca2ea509ad4a9e3673a7652100889535d9d73d3434f02bc07f0ded2f65187c"),
        )
        .await
        .expect("在途哈希一致时校验成功");
    assert!(
        client
            .verify_file_with_known_local(&local, "/uploaded.txt", Some("bad_hash_digest"))
            .await
            .is_err(),
        "在途哈希不一致时校验必须失败"
    );
    tokio::fs::write(&local, b"tampered").await.unwrap();
    assert!(
        client.verify_file(&local, "/uploaded.txt").await.is_err(),
        "本地内容被篡改后校验必须失败"
    );
    tokio::fs::write(&local, b"hello sftp").await.unwrap();

    let downloaded = dir.path().join("downloaded.txt");
    let transferred = client
        .download("/uploaded.txt", &downloaded, |_, _| {})
        .await
        .expect("download");
    assert_eq!(transferred, 10);
    assert_eq!(
        tokio::fs::read(&downloaded).await.unwrap(),
        b"hello sftp".to_vec()
    );
    assert_eq!(
        modified_seconds(&downloaded),
        12_345,
        "下载后应保留远端文件修改时间"
    );

    // 覆盖下载：本地存在同名且“尺寸相同但内容不同”的旧文件时，必须整份重写，
    // 不能被当成已完成的传输而跳过（回归：旧实现按尺寸判定续传直接返回）。
    let stale_same_size = dir.path().join("stale-same-size.txt");
    tokio::fs::write(&stale_same_size, b"0123456789")
        .await
        .unwrap();
    let transferred = client
        .download_resumable(
            "/uploaded.txt",
            &stale_same_size,
            TransferStart::Overwrite,
            |_, _| {},
        )
        .await
        .expect("覆盖下载同尺寸旧文件");
    assert_eq!(transferred.transferred, 10);
    assert_eq!(
        tokio::fs::read(&stale_same_size).await.unwrap(),
        b"hello sftp".to_vec(),
        "同尺寸旧文件必须被远端内容完整覆盖"
    );
    client
        .verify_file(&stale_same_size, "/uploaded.txt")
        .await
        .expect("覆盖下载后校验必须通过");

    let oversized_local = dir.path().join("oversized-local.txt");
    tokio::fs::write(&oversized_local, b"0123456789ABCDEF")
        .await
        .unwrap();
    let transferred = client
        .download_resumable(
            "/uploaded.txt",
            &oversized_local,
            TransferStart::Overwrite,
            |_, _| {},
        )
        .await
        .expect("目标更大时应截断重传");
    assert_eq!(transferred.transferred, 10);
    assert!(
        transferred.local_sha256.is_some(),
        "截断全量重传应产生在途哈希"
    );
    assert_eq!(
        tokio::fs::read(&oversized_local).await.unwrap(),
        b"hello sftp".to_vec(),
        "覆盖下载不能保留目标文件多余的尾部"
    );

    // 续传下载：本地已有的前缀确实是远端前缀时才从偏移处继续，
    // 结束后按实际字节数收尾，多出的旧尾部被截断。
    let resumed_local = dir.path().join("resumed.txt");
    tokio::fs::write(&resumed_local, b"hello sftpEXTRA")
        .await
        .unwrap();
    let transferred = client
        .download_resumable(
            "/uploaded.txt",
            &resumed_local,
            TransferStart::Continue { offset: 6 },
            |_, _| {},
        )
        .await
        .expect("从前缀续传下载");
    assert_eq!(transferred.transferred, 10);
    assert!(
        transferred.local_sha256.is_none(),
        "续传不产生在途哈希，校验回退到读盘计算"
    );
    assert_eq!(
        tokio::fs::read(&resumed_local).await.unwrap(),
        b"hello sftp".to_vec(),
        "续传下载必须补齐尾部并截断本地多余内容"
    );

    // 续传偏移超出远端长度说明源已变短，断点失效，退回从头覆盖。
    let invalid_resume = dir.path().join("invalid-resume.txt");
    tokio::fs::write(&invalid_resume, b"0123456789ABCDEF")
        .await
        .unwrap();
    let transferred = client
        .download_resumable(
            "/uploaded.txt",
            &invalid_resume,
            TransferStart::Continue { offset: 16 },
            |_, _| {},
        )
        .await
        .expect("越界续传退回覆盖");
    assert_eq!(transferred.transferred, 10);
    assert_eq!(
        tokio::fs::read(&invalid_resume).await.unwrap(),
        b"hello sftp".to_vec()
    );

    let small_local = dir.path().join("small.txt");
    tokio::fs::write(&small_local, b"small").await.unwrap();
    std::fs::write(dir.path().join("remote-larger.txt"), b"0123456789ABCDEF").unwrap();
    let transferred = client
        .upload_resumable(
            &small_local,
            "/remote-larger.txt",
            TransferStart::Overwrite,
            |_, _| {},
        )
        .await
        .expect("远端更大时应截断重传");
    assert_eq!(transferred.transferred, 5);
    assert!(
        transferred.local_sha256.is_some(),
        "截断全量上传应产生在途哈希"
    );
    assert_eq!(
        std::fs::read(dir.path().join("remote-larger.txt")).unwrap(),
        b"small",
        "覆盖上传不能保留远端文件多余的尾部"
    );

    // 覆盖上传：远端存在同名且“尺寸相同但内容不同”的旧文件时，必须整份重写并
    // 通过校验。这是用户报告的核心场景（远端已存在、本地改过内容再上传）。
    tokio::fs::write(dir.path().join("stale-remote.txt"), b"0123456789")
        .await
        .unwrap();
    tokio::fs::write(&small_local, b"hello sftp").await.unwrap();
    let transferred = client
        .upload_resumable(
            &small_local,
            "/stale-remote.txt",
            TransferStart::Overwrite,
            |_, _| {},
        )
        .await
        .expect("覆盖上传同尺寸旧文件");
    assert_eq!(transferred.transferred, 10);
    assert_eq!(
        std::fs::read(dir.path().join("stale-remote.txt")).unwrap(),
        b"hello sftp",
        "同尺寸旧文件必须被本地内容完整覆盖"
    );
    client
        .verify_file(&small_local, "/stale-remote.txt")
        .await
        .expect("覆盖上传后校验必须通过");

    // 续传上传：远端已有的是本任务写入的前缀时从偏移处续写。
    std::fs::write(dir.path().join("resume-remote.txt"), b"hel").unwrap();
    let transferred = client
        .upload_resumable(
            &small_local,
            "/resume-remote.txt",
            TransferStart::Continue { offset: 3 },
            |_, _| {},
        )
        .await
        .expect("从前缀续传上传");
    assert_eq!(transferred.transferred, 10);
    assert_eq!(
        std::fs::read(dir.path().join("resume-remote.txt")).unwrap(),
        b"hello sftp",
        "续传上传必须从前缀之后补齐剩余内容"
    );

    // 远端比源更长时续传：写入结束后必须截断旧尾部。
    std::fs::write(dir.path().join("resume-trim.txt"), b"hel0123456789AB").unwrap();
    let transferred = client
        .upload_resumable(
            &small_local,
            "/resume-trim.txt",
            TransferStart::Continue { offset: 3 },
            |_, _| {},
        )
        .await
        .expect("续传上传并截断旧尾部");
    assert_eq!(transferred.transferred, 10);
    assert_eq!(
        std::fs::read(dir.path().join("resume-trim.txt")).unwrap(),
        b"hello sftp",
        "续传上传必须截断远端残留的旧尾部"
    );

    // 续传偏移超出远端当前长度说明远端已被清理，断点失效，退回从头覆盖。
    std::fs::write(dir.path().join("resume-reset.txt"), b"he").unwrap();
    let transferred = client
        .upload_resumable(
            &small_local,
            "/resume-reset.txt",
            TransferStart::Continue { offset: 8 },
            |_, _| {},
        )
        .await
        .expect("越界续传退回覆盖");
    assert_eq!(transferred.transferred, 10);
    assert!(
        transferred.local_sha256.is_some(),
        "退回覆盖后应产生在途哈希"
    );
    assert_eq!(
        std::fs::read(dir.path().join("resume-reset.txt")).unwrap(),
        b"hello sftp"
    );

    // 9 MiB 往返覆盖深预取（单次 READ 约 255 KiB）与跨多个预取窗口的 EOF
    // 边界；旧实现的 8 MiB 分块分支已移除，这里确认大文件仍能完整往返。
    let large_local = dir.path().join("large-local.bin");
    let large_bytes: Vec<u8> = (0..9 * 1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    tokio::fs::write(&large_local, &large_bytes).await.unwrap();
    let transferred = client
        .upload(&large_local, "/large.bin", |_, _| {})
        .await
        .expect("上传大文件");
    assert_eq!(transferred, large_bytes.len() as u64);
    let large_downloaded = dir.path().join("large-downloaded.bin");
    let transferred = client
        .download("/large.bin", &large_downloaded, |_, _| {})
        .await
        .expect("下载大文件");
    assert_eq!(transferred, large_bytes.len() as u64);
    assert_eq!(
        tokio::fs::read(&large_downloaded).await.unwrap(),
        large_bytes,
        "大文件往返内容必须一致"
    );

    let concurrency_dir = dir.path().join("concurrency-src");
    std::fs::create_dir_all(&concurrency_dir).unwrap();
    let concurrent_one = concurrency_dir.join("one.txt");
    let concurrent_two = concurrency_dir.join("two.txt");
    tokio::fs::write(&concurrent_one, b"first").await.unwrap();
    tokio::fs::write(&concurrent_two, b"second").await.unwrap();
    let (first, second) = tokio::join!(
        client.upload(&concurrent_one, "/concurrent-one.txt", |_, _| {}),
        client.upload(&concurrent_two, "/concurrent-two.txt", |_, _| {})
    );
    assert_eq!(first.expect("并发上传一"), 5);
    assert_eq!(second.expect("并发上传二"), 6);
    assert_eq!(
        std::fs::read(dir.path().join("concurrent-one.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(dir.path().join("concurrent-two.txt")).unwrap(),
        b"second"
    );

    client.create_dir("/folder").await.expect("mkdir");
    client
        .rename("/uploaded.txt", "/folder/moved.txt")
        .await
        .expect("rename");
    let (_, entries) = client.list("/folder").await.expect("list folder");
    assert!(entries.iter().any(|entry| entry.name == "moved.txt"));
    client
        .delete("/folder/moved.txt", false)
        .await
        .expect("delete file");
    client.delete("/folder", true).await.expect("delete folder");

    client
        .create_dir("/recursive")
        .await
        .expect("mkdir recursive");
    client
        .create_dir("/recursive/a")
        .await
        .expect("mkdir recursive/a");
    client
        .create_dir("/recursive/a/b")
        .await
        .expect("mkdir recursive/a/b");
    std::fs::write(dir.path().join("recursive/root.txt"), b"root").unwrap();
    std::fs::write(dir.path().join("recursive/a/one.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("recursive/a/b/two.txt"), b"two").unwrap();
    // Windows 普通 CI 账户不能创建文件符号链接，mock 在非 Unix 平台会返回
    // OpUnsupported；链接相关行为由 Linux/macOS 覆盖，递归删除本身仍全平台执行。
    #[cfg(unix)]
    client
        .symlink("/seed.txt", "/recursive/seed.link")
        .await
        .expect("symlink inside recursive dir");
    client
        .delete("/recursive", true)
        .await
        .expect("非空目录应可递归删除");
    assert!(!dir.path().join("recursive").exists());
    #[cfg(unix)]
    assert!(
        dir.path().join("seed.txt").exists(),
        "递归删除不得跟随符号链接误删目标"
    );

    let meta = client.stat("/seed.txt").await.expect("stat seed");
    assert!(!meta.is_dir);
    assert!(!meta.is_symlink);
    assert_eq!(meta.size, 4);
    assert!(meta.mtime.is_some());

    #[cfg(unix)]
    {
        client
            .symlink("/seed.txt", "/seed.link")
            .await
            .expect("create symlink");
        let link_meta = client.stat("/seed.link").await.expect("stat symlink");
        assert!(link_meta.is_symlink);
        assert_eq!(link_meta.link_target.as_deref(), Some("/seed.txt"));
        assert_eq!(
            std::fs::read_link(dir.path().join("seed.link")).expect("read created link"),
            std::path::PathBuf::from("/seed.txt")
        );
        client
            .delete("/seed.link", false)
            .await
            .expect("delete symlink");
        assert!(!dir.path().join("seed.link").exists());
        assert!(dir.path().join("seed.txt").exists());
    }

    let local_tree = dir.path().join("local-tree");
    std::fs::create_dir_all(local_tree.join("src")).unwrap();
    std::fs::create_dir_all(local_tree.join("empty/nested")).unwrap();
    std::fs::create_dir_all(local_tree.join(".git/objects")).unwrap();
    std::fs::create_dir_all(local_tree.join("node_modules/pkg")).unwrap();
    std::fs::write(local_tree.join("src/main.rs"), b"fn main() {}\n").unwrap();
    set_modified(&local_tree.join("src/main.rs"), 5_000);
    std::fs::write(local_tree.join(".git/config"), b"[core]\n").unwrap();
    std::fs::write(
        local_tree.join("node_modules/pkg/index.js"),
        b"module.exports = 1;\n",
    )
    .unwrap();
    std::fs::write(local_tree.join("cache.tmp"), b"temporary").unwrap();

    let filter = TransferFilter::from_text(".git/\nnode_modules/\n*.tmp");
    let expected_tree_bytes = "fn main() {}\n".len() as u64;
    let summary = client
        .upload_dir(&local_tree, "/tree", &filter, verify_options(), |_, _| {})
        .await
        .expect("upload directory");
    assert_eq!(summary.transferred, expected_tree_bytes);
    assert!(summary.skipped >= 3, "应跳过 .git、node_modules 与 *.tmp");

    let (_, tree_entries) = client.list("/tree").await.expect("list uploaded tree");
    assert!(
        tree_entries
            .iter()
            .any(|entry| entry.name == "src" && entry.is_dir)
    );
    assert!(
        tree_entries
            .iter()
            .any(|entry| entry.name == "empty" && entry.is_dir)
    );
    assert!(!tree_entries.iter().any(|entry| entry.name == ".git"));
    assert!(
        !tree_entries
            .iter()
            .any(|entry| entry.name == "node_modules")
    );
    assert!(!tree_entries.iter().any(|entry| entry.name == "cache.tmp"));
    let empty_meta = client.stat("/tree/empty/nested").await.expect("empty dir");
    assert!(empty_meta.is_dir);
    assert_eq!(
        client
            .stat("/tree/src/main.rs")
            .await
            .expect("stat uploaded tree file")
            .mtime,
        Some(5_000)
    );

    let downloaded_tree = dir.path().join("downloaded-tree");
    let summary = client
        .download_dir(
            "/tree",
            &downloaded_tree,
            &filter,
            verify_options(),
            |_, _| {},
        )
        .await
        .expect("download directory");
    assert_eq!(summary.transferred, expected_tree_bytes);
    assert_eq!(
        std::fs::read(downloaded_tree.join("src/main.rs")).unwrap(),
        b"fn main() {}\n"
    );
    assert_eq!(
        modified_seconds(&downloaded_tree.join("src/main.rs")),
        5_000
    );
    assert!(downloaded_tree.join("empty/nested").is_dir());
    assert!(!downloaded_tree.join(".git").exists());

    let invalid_filter = TransferFilter::from_text("[broken");
    assert!(
        client
            .upload_dir(
                &local_tree,
                "/invalid",
                &invalid_filter,
                verify_options(),
                |_, _| {}
            )
            .await
            .is_err(),
        "非法过滤规则应直接失败"
    );

    let sync_local = dir.path().join("sync-local");
    let sync_remote = dir.path().join("sync-remote");
    std::fs::create_dir_all(&sync_local).unwrap();
    std::fs::create_dir_all(&sync_remote).unwrap();
    std::fs::create_dir_all(sync_local.join("empty-local")).unwrap();
    std::fs::create_dir_all(sync_local.join(".git")).unwrap();
    std::fs::create_dir_all(sync_remote.join(".git")).unwrap();
    std::fs::write(sync_local.join(".git/config"), b"local-git").unwrap();
    std::fs::write(sync_remote.join(".git/config"), b"remote-git").unwrap();
    std::fs::write(sync_local.join("same.txt"), b"same").unwrap();
    std::fs::write(sync_remote.join("same.txt"), b"same").unwrap();
    set_modified(&sync_local.join("same.txt"), 1_000);
    set_modified(&sync_remote.join("same.txt"), 1_000);
    std::fs::write(sync_local.join("local-newer.txt"), b"local-newer!").unwrap();
    std::fs::write(sync_remote.join("local-newer.txt"), b"remote-newer").unwrap();
    set_modified(&sync_local.join("local-newer.txt"), 2_000);
    set_modified(&sync_remote.join("local-newer.txt"), 1_000);
    std::fs::write(sync_local.join("remote-newer.txt"), b"local-newer!").unwrap();
    std::fs::write(sync_remote.join("remote-newer.txt"), b"remote-newer").unwrap();
    set_modified(&sync_local.join("remote-newer.txt"), 1_000);
    set_modified(&sync_remote.join("remote-newer.txt"), 2_000);
    std::fs::write(sync_local.join("local-only.txt"), b"local-only").unwrap();
    std::fs::write(sync_remote.join("remote-only.txt"), b"remote-only!").unwrap();
    std::fs::write(sync_local.join("conflict"), b"file").unwrap();
    std::fs::create_dir_all(sync_remote.join("conflict")).unwrap();
    std::fs::write(sync_remote.join("conflict/child.txt"), b"child").unwrap();

    let filter = TransferFilter::from_text(".git/");
    let comparison = client
        .compare_directories(&sync_local, "/sync-remote", &filter)
        .await
        .expect("compare directories");
    assert_eq!(comparison.skipped, 2, "两端各有被排除的 .git 目录");
    let status_of = |path: &str| {
        comparison
            .entries
            .iter()
            .find(|entry| entry.relative_path == path)
            .map(|entry| entry.status)
    };
    assert_eq!(
        status_of("local-newer.txt"),
        Some(DirDiffStatus::LocalNewer)
    );
    assert_eq!(
        status_of("remote-newer.txt"),
        Some(DirDiffStatus::RemoteNewer)
    );
    assert_eq!(status_of("local-only.txt"), Some(DirDiffStatus::LocalOnly));
    assert_eq!(
        status_of("remote-only.txt"),
        Some(DirDiffStatus::RemoteOnly)
    );
    assert_eq!(status_of("empty-local"), Some(DirDiffStatus::LocalOnly));
    assert_eq!(status_of("conflict"), Some(DirDiffStatus::TypeMismatch));
    assert_eq!(
        status_of("conflict/child.txt"),
        Some(DirDiffStatus::TypeMismatch),
        "祖先类型冲突必须传染到子树"
    );
    assert!(
        !comparison
            .entries
            .iter()
            .any(|entry| entry.relative_path == "same.txt")
    );

    let items = comparison
        .entries
        .iter()
        .filter_map(|entry| entry.sync_item())
        .collect::<Vec<_>>();
    let expected_sync_bytes = items.iter().map(|item| item.size).sum::<u64>();
    let summary = client
        .sync_items(
            &sync_local,
            "/sync-remote",
            &items,
            verify_options(),
            |_, _| {},
        )
        .await
        .expect("sync directories");
    assert_eq!(summary.transferred, expected_sync_bytes);
    assert_eq!(
        std::fs::read(sync_remote.join("local-only.txt")).unwrap(),
        b"local-only"
    );
    assert_eq!(
        std::fs::read(sync_remote.join("local-newer.txt")).unwrap(),
        b"local-newer!"
    );
    assert_eq!(
        std::fs::read(sync_local.join("remote-newer.txt")).unwrap(),
        b"remote-newer"
    );
    assert_eq!(
        std::fs::read(sync_local.join("remote-only.txt")).unwrap(),
        b"remote-only!"
    );
    assert!(sync_remote.join("empty-local").is_dir());
    assert!(sync_local.join("conflict").is_file());
    assert!(sync_remote.join("conflict").is_dir());
    assert_eq!(
        std::fs::read(sync_remote.join(".git/config")).unwrap(),
        b"remote-git",
        "被排除的远端目录不应被同步修改"
    );
    assert!(sync_local.join(".git/config").exists());

    let comparison_after_sync = client
        .compare_directories(&sync_local, "/sync-remote", &filter)
        .await
        .expect("compare after sync");
    assert!(
        comparison_after_sync
            .entries
            .iter()
            .all(|entry| entry.status == DirDiffStatus::TypeMismatch),
        "同步后除类型冲突外不应残留差异: {:?}",
        comparison_after_sync.entries
    );

    client.close().await;
    drop(client);
    drop(io);
    let _ = tokio::time::timeout(Duration::from_secs(3), join).await;
    server_task.abort();
}

/// 测试统一使用完整 SHA-256 校验，覆盖目录与同步链路的校验选项传递。
fn verify_options() -> VerifyOptions {
    VerifyOptions::enabled(
        transom_core::VerifyMode::FullSha256,
        ChecksumAlgorithm::Sha256,
    )
}

fn set_modified(path: &std::path::Path, seconds: u64) {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("打开文件以设置修改时间");
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
        .expect("设置文件修改时间");
}

fn modified_seconds(path: &std::path::Path) -> u64 {
    std::fs::metadata(path)
        .expect("读取文件属性")
        .modified()
        .expect("读取修改时间")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("修改时间早于 Unix 纪元")
        .as_secs()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upload_interrupted_does_not_corrupt_existing_remote_file() {
    let dir = tempfile::tempdir().unwrap();
    let remote_file = dir.path().join("critical_config.conf");
    let original_content = b"ORIGINAL_VALID_PRODUCTION_CONFIG_DATA";
    std::fs::write(&remote_file, original_content).unwrap();

    let known_hosts =
        Arc::new(SqliteKnownHostsStore::new(
            DbHandle::open(dir.path().join("known_hosts_2.db")).unwrap(),
        ));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut server_config = server::Config {
        inactivity_timeout: None,
        ..Default::default()
    };
    server_config
        .keys
        .push(PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).unwrap());
    let server_config = Arc::new(server_config);
    let server_root = Arc::new(dir.path().to_path_buf());
    let server_task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let handle = server::run_stream(
            server_config,
            socket,
            TestServer::new(server_root).new_client(None),
        )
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
            allow_keyboard_interactive: false,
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

    let SshSession {
        io, join, remote, ..
    } = session;
    let client = SftpClient::open(&remote).await.expect("open sftp");

    // 准备一个足够大的本地新文件用于覆盖上传，确保在收到首个进度通知后有充足窗口在完成前取消
    let local_file = dir.path().join("new_config.conf");
    let new_content = vec![0x58u8; 4 * 1024 * 1024]; // 4 MiB
    std::fs::write(&local_file, &new_content).unwrap();

    let chunk_sent = Arc::new(tokio::sync::Notify::new());
    let notified = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // 启动上传并在首个分块传输后立即 abort 取消（模拟用户点击取消或 SftpCancel）
    let upload_task = tokio::spawn({
        let client = client.clone();
        let local_file = local_file.clone();
        let chunk_sent = Arc::clone(&chunk_sent);
        let notified = Arc::clone(&notified);
        async move {
            client
                .upload(
                    &local_file,
                    "/critical_config.conf",
                    move |transferred, _| {
                        if transferred > 0
                            && !notified.swap(true, std::sync::atomic::Ordering::SeqCst)
                        {
                            chunk_sent.notify_one();
                        }
                    },
                )
                .await
        }
    });

    // 等待首个数据块开始写入临时文件后立即强制 abort 取消，消除固定 sleep 在高速宿主上的竞态
    tokio::time::timeout(Duration::from_secs(5), chunk_sent.notified())
        .await
        .expect("等待上传进度通知超时");
    upload_task.abort();
    let _ = upload_task.await;

    // 核心断言：由于采用了临时文件暂存保护机制，远端既有的 critical_config.conf 绝对未被截断或损坏！
    let remote_content_after_cancel =
        std::fs::read(&remote_file).expect("读取被取消覆盖的远端文件");
    assert_eq!(
        remote_content_after_cancel, original_content,
        "上传一半被取消后，远端原本的正常文件必须完好无损，绝对不允许被提前覆盖或截断"
    );

    // 紧接着再次发起完整的覆盖上传
    let transferred = client
        .upload(&local_file, "/critical_config.conf", |_, _| {})
        .await
        .expect("覆盖上传成功");
    assert_eq!(transferred, new_content.len() as u64);

    // 验证完成全量传输后，远端文件被原子替换为新内容
    let final_content = std::fs::read(&remote_file).expect("读取覆盖后的远端文件");
    assert_eq!(final_content, new_content, "最终内容必须正确替换");

    client.close().await;
    drop(client);
    drop(io);
    let _ = tokio::time::timeout(Duration::from_secs(3), join).await;
    server_task.abort();
}
