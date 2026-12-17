//! 会话表单保存时的钥匙串写操作单元测试。

use super::{SecretWrite, session_secret_writes};
use crate::session_form::BuiltSession;
use transom_core::{Connection, SecretKind, Session, SshConnection};
use zeroize::Zeroizing;

fn built(password: Option<&str>, passphrase: Option<&str>) -> BuiltSession {
    BuiltSession {
        session: Session::new(
            "测试会话",
            Connection::Ssh(SshConnection::new("10.0.0.1", "root")),
        ),
        folder_path: None,
        password: password.map(|value| Zeroizing::new(value.to_string())),
        key_passphrase: passphrase.map(|value| Zeroizing::new(value.to_string())),
    }
}

/// 空输入框（没有新口令）不得生成删除指令，编辑会话不能误删钥匙串原口令。
#[test]
fn blank_input_never_deletes_stored_secret() {
    let empty = built(None, None);
    assert!(session_secret_writes(&empty, false, false).is_empty());
    assert!(session_secret_writes(&empty, true, true).is_empty());
}

/// 输入新口令时写入对应槽位；引用凭据模板的会话不写自身会话槽位。
#[test]
fn non_empty_input_writes_session_slot_only() {
    let with_secret = built(Some("p@ss"), Some("phrase"));
    let writes = session_secret_writes(&with_secret, true, true);
    assert_eq!(writes.len(), 2);
    assert!(matches!(
        &writes[0],
        SecretWrite::Set(key, value)
            if key.kind == SecretKind::Password && value.as_str() == "p@ss"
    ));
    assert!(matches!(
        &writes[1],
        SecretWrite::Set(key, value)
            if key.kind == SecretKind::KeyPassphrase && value.as_str() == "phrase"
    ));

    let mut via_identity = with_secret;
    via_identity.session.identity_id = Some(transom_core::IdentityId::new());
    assert!(session_secret_writes(&via_identity, true, true).is_empty());
}
