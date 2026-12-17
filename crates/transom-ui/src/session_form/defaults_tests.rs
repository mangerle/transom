//! 会话表单默认值与既有认证保存标记单元测试。

use super::base_save_flags;
use transom_core::{AuthMethod, Connection, MoshConnection, Session, SshConnection};

#[test]
fn base_save_flags_follow_previous_auth_method() {
    let mut session = Session::new(
        "测试",
        Connection::Ssh(SshConnection::new("10.0.0.1", "root")),
    );
    assert_eq!(base_save_flags(Some(&session)), (false, false));
    if let Connection::Ssh(ssh) = &mut session.connection {
        ssh.auth = AuthMethod::Password { save: true };
    }
    assert_eq!(base_save_flags(Some(&session)), (true, false));
    if let Connection::Ssh(ssh) = &mut session.connection {
        ssh.auth = AuthMethod::PrivateKey {
            path: std::path::PathBuf::from("/k"),
            cert_path: None,
            save_passphrase: true,
        };
    }
    assert_eq!(base_save_flags(Some(&session)), (false, true));

    let mosh = Session::new(
        "测试-mosh",
        Connection::Mosh(MoshConnection::new("10.0.0.2", "root")),
    );
    assert_eq!(base_save_flags(Some(&mosh)), (false, false));
    assert_eq!(base_save_flags(None), (false, false));
}
