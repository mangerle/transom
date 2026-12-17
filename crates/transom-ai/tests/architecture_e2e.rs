//! 架构级端到端验证：本地 Mock OpenAI 服务 + 自动压缩持久化 + 结构化历史回放。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use transom_ai::runner::build_dyn_model;
use transom_ai::{
    RunInput, RunLimits, ToolRuntimeContext, context_budget_for_run, estimate_tool_schema_tokens,
    prepare_run_context, run_prepared_with_model_factory,
};
use transom_ai_contracts::approval::{ApprovalGrantStore, ApprovalScope};
use transom_ai_contracts::config::{ModelTarget, ProviderProtocol};
use transom_ai_contracts::policy::ExecutionMode;
use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind, SessionScope};
use transom_ai_contracts::thinking::{ThinkingEffort, ThinkingSwitch};

const SUMMARY_MARKER: &str = "END2END_SUMMARY";
const ANSWER_TEXT: &str = "端到端回答：检查完成";
const TINY_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(header_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let body_start = header_end + 4;
            while buffer.len() < body_start + content_length {
                let read = stream.read(&mut chunk).await.ok()?;
                if read == 0 {
                    break;
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let body_end = (body_start + content_length).min(buffer.len());
            return Some(String::from_utf8_lossy(&buffer[body_start..body_end]).into_owned());
        }
    }
}

fn sse_reply(content: &str) -> String {
    let chunk = serde_json::json!({
        "id": "chatcmpl-e2e",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": content },
            "finish_reason": null
        }]
    });
    let finish = serde_json::json!({
        "id": "chatcmpl-e2e",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 321, "completion_tokens": 17, "total_tokens": 338 }
    });
    format!("data: {chunk}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
}

async fn spawn_mock_openai_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定测试端口失败");
    let addr = listener.local_addr().expect("读取测试端口失败");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_for_task = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let requests = requests_for_task.clone();
            tokio::spawn(async move {
                let Some(body) = read_http_request(&mut stream).await else {
                    return;
                };
                let content = if body.contains("<conversation>") {
                    format!("## 目标\n- 端到端验证\n## 关键上下文\n- 测试摘要标记 {SUMMARY_MARKER}")
                } else {
                    ANSWER_TEXT.to_owned()
                };
                requests.lock().push(body);
                let sse = sse_reply(&content);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/v1"), requests)
}

fn user_entry(text: &str) -> SessionEntry {
    SessionEntry::new(
        None,
        SessionEntryKind::Message {
            role: ChatRole::User,
            text: text.to_owned(),
            images: Vec::new(),
            model: None,
            tokens_per_sec: None,
            usage: None,
        },
    )
}

fn assistant_entry(text: &str) -> SessionEntry {
    SessionEntry::new(
        None,
        SessionEntryKind::Message {
            role: ChatRole::Assistant,
            text: text.to_owned(),
            images: Vec::new(),
            model: Some("mock-model".to_owned()),
            tokens_per_sec: None,
            usage: None,
        },
    )
}

#[tokio::test]
async fn auto_compaction_and_structured_replay_work_end_to_end_against_http_model() {
    let (base_url, requests) = spawn_mock_openai_server().await;
    let mut history = Vec::new();
    for idx in 0..16 {
        history.push(user_entry(&format!(
            "历史用户问题 {idx}：{}",
            "排查服务异常".repeat(40)
        )));
        history.push(assistant_entry(&format!(
            "历史助手回答 {idx}：{}",
            "已定位日志路径".repeat(40)
        )));
    }
    history.push(SessionEntry::new(
        None,
        SessionEntryKind::Message {
            role: ChatRole::User,
            text: "请查看截图".to_owned(),
            images: vec![format!("data:image/png;base64,{TINY_PNG}")],
            model: None,
            tokens_per_sec: None,
            usage: None,
        },
    ));
    history.push(SessionEntry::new(
        None,
        SessionEntryKind::ToolRecord {
            tool_name: "remote_exec".to_owned(),
            summary: "systemctl status nginx".to_owned(),
            output: "active (running)".to_owned(),
            ok: true,
            duration_ms: 12,
            approved: Some(true),
            diff_preview: None,
            revert_target_path: None,
            revert_backup_path: None,
        },
    ));

    let target = ModelTarget {
        protocol: ProviderProtocol::OpenAi,
        base_url,
        api_key: "test-key".to_owned(),
        model: "mock-model".to_owned(),
        vision: true,
        effort: Some(ThinkingEffort::Low),
        thinking_switch: ThinkingSwitch::default(),
        max_tokens: Some(1024),
        context_window: 8192,
    };
    let (events, mut event_rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let tool_events = events.clone();
    let mut input = RunInput {
        target: target.clone(),
        session_cache_key: "conv-e2e".to_owned(),
        prompt: "请总结结果".to_owned(),
        images_base64: Vec::new(),
        history_branch: history,
        working_state_md: None,
        limits: RunLimits::default(),
        memory: Default::default(),
        active_skill_prompt: None,
        goal_context: None,
        available_skills: Vec::new(),
        response_language: None,
        execution_mode: Arc::new(RwLock::new(ExecutionMode::Manual)),
        plan_mode: false,
        exec_policy_rules: Vec::new(),
        approval_scope: ApprovalScope::global("conv-e2e"),
        approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::new())),
        hook_executor: None,
        max_turns: 1,
        tool_ctx: ToolRuntimeContext::minimal(SessionScope::Global, tool_events, cancel.clone()),
        events,
        cancel,
        steer_queue: Arc::new(Mutex::new(VecDeque::new())),
    };

    let prepared = tokio::time::timeout(Duration::from_secs(10), prepare_run_context(&mut input))
        .await
        .expect("自动压缩准备超时")
        .expect("自动压缩准备失败");
    assert_eq!(
        prepared.new_entries.len(),
        1,
        "应持久化且仅追加一个压缩检查点"
    );
    let summary = prepared.compaction_summary.clone().expect("应生成摘要");
    assert!(
        summary.contains(SUMMARY_MARKER),
        "摘要应来自模型响应: {summary}"
    );
    let breakdown = context_budget_for_run(&input, estimate_tool_schema_tokens(&input.tool_ctx))
        .finalize_turn(Default::default());
    assert_eq!(
        breakdown.used_tokens,
        breakdown.system_tokens
            + breakdown.memory_tokens
            + breakdown.tools_tokens
            + breakdown.history_tokens
            + breakdown.tool_output_tokens
            + breakdown.image_tokens
            + breakdown.other_tokens
    );

    tokio::time::timeout(
        Duration::from_secs(10),
        run_prepared_with_model_factory(move || build_dyn_model(&target), input),
    )
    .await
    .expect("主模型调用超时")
    .expect("主模型调用失败");

    let mut saw_answer = false;
    let mut reported_usage = false;
    while let Ok(event) = event_rx.try_recv() {
        if let transom_ai::AgentEvent::TurnEnd(turn) = event {
            assert!(
                turn.text.contains(ANSWER_TEXT),
                "模型回答不一致: {}",
                turn.text
            );
            saw_answer = true;
            if turn.input_tokens == 321 && turn.output_tokens == 17 {
                reported_usage = true;
            }
        }
    }
    assert!(saw_answer, "应收到 TurnEnd 事件");
    assert!(reported_usage, "应解析供应商真实 usage");

    let bodies = requests.lock().clone();
    assert!(
        bodies.len() >= 2,
        "应至少包含摘要请求与主请求: {}",
        bodies.len()
    );
    let main_body = bodies
        .iter()
        .find(|body| !body.contains("<conversation>"))
        .expect("应找到主模型请求");
    assert!(main_body.contains(SUMMARY_MARKER), "主请求应包含压缩摘要");
    assert!(main_body.contains("image_url"), "主请求应回放历史图片");
    assert!(
        main_body.contains("tool_calls"),
        "主请求应保留结构化工具调用"
    );
    assert!(
        main_body.contains("\"role\":\"tool\""),
        "主请求应保留工具结果消息"
    );
    assert!(main_body.contains("请总结结果"), "主请求应包含当前提问");
}

#[cfg(unix)]
#[tokio::test]
async fn acp_connection_reuses_process_and_session_across_turns() {
    use std::os::unix::fs::PermissionsExt as _;
    use transom_ai::{AcpAgentConfig, AcpConnection, AcpRunInput};
    use transom_ai_contracts::policy::HostProtection;

    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let log_path = dir.path().join("acp.log");
    let script_path = dir.path().join("fake_acp.py");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, sys
log = open({log_path:?}, "a", encoding="utf-8")
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    log.write((method or "unknown") + "\n")
    log.flush()
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"agentCapabilities":{{}}}}}}), flush=True)
    elif method == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"sessionId":"ext-reuse-1","configOptions":[]}}}}), flush=True)
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"ACP回答"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":req_id,"result":{{"usage":{{"inputTokens":11,"outputTokens":7}}}}}}), flush=True)
"#
    );
    std::fs::write(&script_path, script).expect("写入假 ACP 脚本失败");
    let mut perms = std::fs::metadata(&script_path)
        .expect("读取脚本属性失败")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("设置脚本权限失败");

    let (events, mut rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let input = AcpRunInput {
        agent: AcpAgentConfig {
            id: "fake-acp".to_owned(),
            name: "Fake ACP".to_owned(),
            command: "python3".to_owned(),
            args: vec![script_path.display().to_string()],
            enabled: true,
            ..Default::default()
        },
        prompt: "你好".to_owned(),
        model: None,
        effort: None,
        images_base64: Vec::new(),
        cwd: None,
        resume: None,
        session_capture: None,
        mcp_stdio_exe: None,
        extra_mcp_servers: Vec::new(),
        events,
        execution_mode: Arc::new(RwLock::new(ExecutionMode::Manual)),
        protection: HostProtection::Normal,
        plan_mode: false,
        exec_policy_rules: Vec::new(),
        approval_scope: ApprovalScope::global("conv-acp"),
        approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::new())),
        cancel,
    };
    let mut connection = AcpConnection::new();
    tokio::time::timeout(Duration::from_secs(5), connection.run_turn(&input))
        .await
        .expect("ACP 第一轮超时")
        .expect("ACP 第一轮失败");
    tokio::time::timeout(Duration::from_secs(5), connection.run_turn(&input))
        .await
        .expect("ACP 第二轮超时")
        .expect("ACP 第二轮失败");
    connection.shutdown("Fake ACP").await;

    let log = std::fs::read_to_string(&log_path).expect("读取 ACP 日志失败");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines.iter().filter(|line| **line == "initialize").count(),
        1,
        "连接复用不应重复握手: {lines:?}"
    );
    assert_eq!(
        lines.iter().filter(|line| **line == "session/new").count(),
        1,
        "连接复用不应重复创建外部会话: {lines:?}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| **line == "session/prompt")
            .count(),
        2,
        "两轮各应发送一次 prompt: {lines:?}"
    );
    let mut turn_ends = 0usize;
    while let Ok(event) = rx.try_recv() {
        if let transom_ai::AgentEvent::TurnEnd(turn) = event {
            assert!(turn.text.contains("ACP回答"));
            assert!(turn.usage_reported);
            assert_eq!(turn.input_tokens, 11);
            assert_eq!(turn.output_tokens, 7);
            turn_ends += 1;
        }
    }
    assert_eq!(turn_ends, 2, "两轮应各产生一个 TurnEnd 事件");
}

#[cfg(unix)]
#[tokio::test]
async fn acp_failure_surfaces_bounded_stderr_tail() {
    use std::os::unix::fs::PermissionsExt as _;
    use transom_ai::{AcpAgentConfig, AcpConnection, AcpRunInput};
    use transom_ai_contracts::policy::HostProtection;

    if std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let script_path = dir.path().join("broken_acp.py");
    std::fs::write(
        &script_path,
        "#!/usr/bin/env python3\nimport sys\nsys.stderr.write('BOOM_STDERR_MARKER\\n')\nsys.stderr.flush()\nsys.exit(3)\n",
    )
    .expect("写入失败脚本失败");
    let mut perms = std::fs::metadata(&script_path)
        .expect("读取脚本属性失败")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).expect("设置脚本权限失败");

    let (events, _rx) = mpsc::channel(8);
    let input = AcpRunInput {
        agent: AcpAgentConfig {
            id: "broken-acp".to_owned(),
            name: "Broken ACP".to_owned(),
            command: "python3".to_owned(),
            args: vec![script_path.display().to_string()],
            enabled: true,
            ..Default::default()
        },
        prompt: "你好".to_owned(),
        model: None,
        effort: None,
        images_base64: Vec::new(),
        cwd: None,
        resume: None,
        session_capture: None,
        mcp_stdio_exe: None,
        extra_mcp_servers: Vec::new(),
        events,
        execution_mode: Arc::new(RwLock::new(ExecutionMode::Manual)),
        protection: HostProtection::Normal,
        plan_mode: false,
        exec_policy_rules: Vec::new(),
        approval_scope: ApprovalScope::global("conv-acp-broken"),
        approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::new())),
        cancel: CancellationToken::new(),
    };
    let mut connection = AcpConnection::new();
    let error = tokio::time::timeout(Duration::from_secs(5), connection.run_turn(&input))
        .await
        .expect("ACP 失败场景超时")
        .expect_err("子进程直接退出应返回错误");
    let message = error.to_string();
    assert!(
        message.contains("stderr 尾部") && message.contains("BOOM_STDERR_MARKER"),
        "错误应包含 stderr 诊断: {message}"
    );
}

struct RecordingHookExecutor {
    seen: Arc<Mutex<Vec<transom_ai::HookContext>>>,
}

impl transom_ai::HookExecutor for RecordingHookExecutor {
    fn execute<'a>(
        &'a self,
        event: transom_ai::HookEvent,
        ctx: &'a transom_ai::HookContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = transom_ai::HookOutcome> + Send + 'a>>
    {
        Box::pin(async move {
            if event == transom_ai::HookEvent::PostToolUse {
                self.seen.lock().push(ctx.clone());
                return transom_ai::HookOutcome {
                    blocked_reason: None,
                    notes: vec!["POST_HOOK_NOTE".to_owned()],
                };
            }
            transom_ai::HookOutcome::default()
        })
    }
}

async fn spawn_tool_call_mock_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定 Hook 测试端口失败");
    let addr = listener.local_addr().expect("读取 Hook 测试端口失败");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let requests_for_task = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let requests = requests_for_task.clone();
            tokio::spawn(async move {
                let Some(body) = read_http_request(&mut stream).await else {
                    return;
                };
                let already_tool_result = body.contains("\"role\":\"tool\"");
                requests.lock().push(body);
                let sse = if already_tool_result {
                    sse_reply("最终回答：Hook 反馈已收到")
                } else {
                    let args = r#"{"title":"测试计划","steps":[{"text":"执行检查","status":"in_progress"}]}"#;
                    let tool_chunk = serde_json::json!({
                        "id": "chatcmpl-hook",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-model",
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "role": "assistant",
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_hook_1",
                                    "type": "function",
                                    "function": { "name": "update_plan", "arguments": args }
                                }]
                            },
                            "finish_reason": null
                        }]
                    });
                    let finish = serde_json::json!({
                        "id": "chatcmpl-hook",
                        "object": "chat.completion.chunk",
                        "created": 1,
                        "model": "mock-model",
                        "choices": [{
                            "index": 0,
                            "delta": {},
                            "finish_reason": "tool_calls"
                        }],
                        "usage": { "prompt_tokens": 100, "completion_tokens": 12, "total_tokens": 112 }
                    });
                    format!("data: {tool_chunk}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/v1"), requests)
}

#[tokio::test]
async fn post_tool_hook_feedback_is_injected_into_model_tool_result() {
    let (base_url, requests) = spawn_tool_call_mock_server().await;
    let target = ModelTarget {
        protocol: ProviderProtocol::OpenAi,
        base_url,
        api_key: "test-key".to_owned(),
        model: "mock-model".to_owned(),
        vision: false,
        effort: Some(ThinkingEffort::Low),
        thinking_switch: ThinkingSwitch::default(),
        max_tokens: Some(1024),
        context_window: 8192,
    };
    let (events, mut rx) = mpsc::channel(32);
    let cancel = CancellationToken::new();
    let tool_events = events.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hook = RecordingHookExecutor { seen: seen.clone() };
    let input = RunInput {
        target: target.clone(),
        session_cache_key: "conv-hook".to_owned(),
        prompt: "执行计划检查".to_owned(),
        images_base64: Vec::new(),
        history_branch: Vec::new(),
        working_state_md: None,
        limits: RunLimits::default(),
        memory: Default::default(),
        active_skill_prompt: None,
        goal_context: None,
        available_skills: Vec::new(),
        response_language: None,
        execution_mode: Arc::new(RwLock::new(ExecutionMode::Auto)),
        plan_mode: false,
        exec_policy_rules: Vec::new(),
        approval_scope: ApprovalScope::global("conv-hook"),
        approval_grants: Arc::new(RwLock::new(ApprovalGrantStore::new())),
        hook_executor: Some(Arc::new(hook)),
        max_turns: 4,
        tool_ctx: ToolRuntimeContext::minimal(SessionScope::Global, tool_events, cancel.clone()),
        events,
        cancel,
        steer_queue: Arc::new(Mutex::new(VecDeque::new())),
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        run_prepared_with_model_factory(move || build_dyn_model(&target), input),
    )
    .await
    .expect("Hook 闭环运行超时")
    .expect("Hook 闭环运行失败");

    let seen = seen.lock().clone();
    assert_eq!(seen.len(), 1, "应执行一次 PostToolUse Hook");
    assert_eq!(seen[0].tool_name.as_deref(), Some("update_plan"));
    assert_eq!(seen[0].tool_ok, Some(true));

    let bodies = requests.lock().clone();
    assert_eq!(bodies.len(), 2, "应先工具调用再二次模型请求");
    let second = &bodies[1];
    assert!(
        second.contains("POST_HOOK_NOTE"),
        "Hook 反馈应进入模型工具结果"
    );
    assert!(
        second.contains("\"role\":\"tool\""),
        "应保留结构化工具结果消息"
    );

    let mut saw_final = false;
    while let Ok(event) = rx.try_recv() {
        if let transom_ai::AgentEvent::TurnEnd(turn) = event
            && turn.text.contains("Hook 反馈已收到")
        {
            saw_final = true;
        }
    }
    assert!(saw_final, "应收到 Hook 闭环后的最终回答");
}
