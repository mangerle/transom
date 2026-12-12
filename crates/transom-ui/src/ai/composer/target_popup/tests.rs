//! 目标会话选择器弹层过滤逻辑单元测试。

use transom_core::SessionId;

use super::{filter_connected_sessions, filter_other_targets};
use crate::app::ai::mention_menu::{AiMentionCandidate, AiMentionKind};
use crate::app::ai::state::{ActiveAiSessionInfo, ActiveAiSessionKind};

fn make_session(name: &str, login: &str) -> ActiveAiSessionInfo {
    ActiveAiSessionInfo {
        kind: ActiveAiSessionKind::Ssh,
        tab_id: transom_core::TabId::new(),
        session_id: SessionId::new(),
        host_name: name.to_owned(),
        login: login.to_owned(),
        platform: "linux".to_owned(),
        protection: Default::default(),
        connected: true,
    }
}

fn make_saved_ssh(token: &str, detail: &str, connected: bool) -> AiMentionCandidate {
    AiMentionCandidate {
        token: token.to_owned(),
        label: token.to_owned(),
        detail: detail.to_owned(),
        kind: AiMentionKind::SshHost {
            connected,
            session_id: SessionId::new(),
        },
    }
}

#[test]
fn filter_other_targets_returns_all_saved_ssh_without_truncation() {
    let mut candidates: Vec<AiMentionCandidate> = (1..=10)
        .map(|i| make_saved_ssh(&format!("host-{i}"), &format!("root@10.0.0.{i}:22"), false))
        .collect();
    candidates.push(AiMentionCandidate {
        token: "local".to_owned(),
        label: "local".to_owned(),
        detail: "本机终端".to_owned(),
        kind: AiMentionKind::Local,
    });
    candidates.push(make_saved_ssh("already-on", "root@10.0.0.99:22", true));

    let all = filter_other_targets(&candidates, "");
    assert_eq!(all.len(), 11);
    assert!(matches!(all[0].kind, AiMentionKind::Local));
}

#[test]
fn filters_connected_and_other_targets_case_insensitively() {
    let connected = vec![
        make_session("prod-web-1", "ubuntu@10.1.0.1:22"),
        make_session("staging-db", "postgres@10.2.0.5:22"),
    ];
    assert_eq!(filter_connected_sessions(&connected, "prod").len(), 1);
    assert_eq!(filter_connected_sessions(&connected, "10.2.0.5").len(), 1);

    let candidates = vec![
        make_saved_ssh("absf_runner", "absf@192.9.200.108:22", false),
        make_saved_ssh("192.9.200.101", "user@192.9.200.101:22", false),
    ];
    let hit = filter_other_targets(&candidates, "absf");
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].token, "absf_runner");
}
