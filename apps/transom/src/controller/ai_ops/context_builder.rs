//! AI 运行期工具上下文（[`ToolRuntimeContext`]）装配器。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use transom_ai::{
    AgentEvent, BulkHostTarget, ConversationSummary, LockedSession, MAX_BULK_TARGETS,
    ResolvedToolTarget, SessionEntry, SessionEntryKind, SessionPromptContext, SessionScope,
    SnapshotBlobStore, ThinkingEffort, ToolRuntimeContext,
};
use transom_core::{AiAppEvent, AiPromptRequest, AppEvent};
use uuid::Uuid;

use super::app_bridge::{
    self, ControllerTargetResolver, HeadlessConnectContext, StoreKnowledgeBridge,
    StoreMemoryBridge, StoreSkillLoader,
};
use super::bridge::{
    HostRuntimeBridge, LazyHeadlessRemoteExecutor, SshRemoteExecutor, SshRemoteFsBridge,
    UiTerminalBridge,
};
use super::subagent;
use crate::controller::state::{ControllerCtx, ControllerState};
use transom_store::AiStore;

struct StoreSnapshotBlobStore {
    store: Arc<AiStore>,
}

#[async_trait::async_trait]
impl SnapshotBlobStore for StoreSnapshotBlobStore {
    async fn save_snapshot(&self, content: &str) -> Result<String, String> {
        let store = self.store.clone();
        let bytes = content.as_bytes().to_vec();
        let blob_id = Uuid::new_v4().to_string();
        tokio::task::spawn_blocking(move || store.save_checkpoint_blob_bytes(&blob_id, &bytes))
            .await
            .map_err(|err| format!("保存快照任务异常终止: {err}"))?
            .map_err(|err| err.to_string())
    }
}

/// 子 Agent 继承父级上下文的配置对象。
pub(super) struct SubagentConfig<'a> {
    pub(super) parent_run_id: &'a str,
    pub(super) goal_id: Option<String>,
    pub(super) goal_context: Option<String>,
    pub(super) target: &'a transom_ai::ModelTarget,
    pub(super) fast_target: Option<&'a transom_ai::ModelTarget>,
    pub(super) memory: &'a transom_ai::MemorySnapshot,
    pub(super) response_language: Option<String>,
    pub(super) exec_policy_rules: &'a [transom_ai::ExecPolicyRule],
    pub(super) hooks: &'a [transom_ai::HookRule],
    pub(super) approval_scope: &'a transom_ai::ApprovalScope,
    pub(super) approval_grants: Arc<parking_lot::RwLock<transom_ai::ApprovalGrantStore>>,
    pub(super) execution_mode: Arc<parking_lot::RwLock<transom_ai::ExecutionMode>>,
}

/// 装配 [`ToolRuntimeContext`] 所需的参数对象。
pub(super) struct ToolContextBuildParams<'a> {
    pub(super) req: &'a AiPromptRequest,
    pub(super) scope: &'a SessionScope,
    pub(super) conversation_id: &'a str,
    pub(super) timeout_secs: u64,
    pub(super) cancel: CancellationToken,
    pub(super) events: mpsc::Sender<AgentEvent>,
    pub(super) subagent_cfg: Option<SubagentConfig<'a>>,
    pub(super) current_turn_entry_id: Arc<parking_lot::RwLock<Option<String>>>,
    /// 本次运行归属的会话目标 ID，供托管任务与桥接层标注归属。
    pub(super) goal_id: Option<String>,
}

pub(super) fn build_tool_context(
    state: &mut ControllerState,
    ctx: &ControllerCtx,
    params: ToolContextBuildParams<'_>,
) -> ToolRuntimeContext {
    let ToolContextBuildParams {
        req,
        scope,
        conversation_id,
        timeout_secs,
        cancel,
        events,
        subagent_cfg,
        current_turn_entry_id,
        goal_id,
    } = params;
    let mut locked_session = None;
    let mut default_target =
        ResolvedToolTarget::new(None, "通用会话", transom_ai::HostProtection::Normal);
    let mut remote_exec: Option<Arc<dyn transom_ai::RemoteExecutor>> = None;
    let mut remote_fs: Option<Arc<dyn transom_ai::RemoteFsExecutor>> = None;
    let mut terminal: Option<Arc<dyn transom_ai::TerminalContextProvider>> = None;
    let mut runtime_inspector: Option<Arc<dyn transom_ai::RuntimeInspector>> = None;
    let mut bulk_hosts: Vec<BulkHostTarget> = Vec::new();

    if matches!(scope, SessionScope::Host(_))
        && let (Some(tab_id), Some(sid)) = (req.tab_id, req.session_id)
        && let Some(managed) = state.sessions.get(&tab_id)
        && let Some(remote) = managed.remote.clone()
    {
        let host_name = req
            .host_name
            .clone()
            .unwrap_or_else(|| "SSH 主机".to_owned());
        let login = req.login.clone().unwrap_or_default();
        let os_platform = req.platform.clone().unwrap_or_else(|| "linux".to_owned());
        default_target =
            ResolvedToolTarget::new(Some(sid.to_string()), host_name.clone(), req.protection);
        locked_session = Some(LockedSession {
            session_id: sid.to_string(),
            prompt_ctx: SessionPromptContext {
                host_name: host_name.clone(),
                login: login.clone(),
                os_platform,
                protection: req.protection,
            },
        });
        let exec = Arc::new(SshRemoteExecutor {
            remote: remote.clone(),
            tasks: Some(state.ai.managed_tasks.clone()),
            host_label: host_name.clone(),
        });
        bulk_hosts.push(BulkHostTarget {
            session_id: sid.to_string(),
            host_name,
            login,
            protection: req.protection,
            executor: exec.clone(),
        });
        remote_exec = Some(exec);
        remote_fs = Some(Arc::new(SshRemoteFsBridge {
            remote: remote.clone(),
            sftp: managed.sftp_client.clone(),
        }));
        terminal = Some(Arc::new(UiTerminalBridge {
            tab_id,
            event_tx: ctx.event_tx.clone(),
            run_resources: state.ai.run_resources.clone(),
            owner_run_id: Some(req.run_id.clone()),
        }));
        runtime_inspector = Some(Arc::new(HostRuntimeBridge { remote }));
    }

    if matches!(scope, SessionScope::Local) {
        let host_name = req
            .host_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "本地终端".to_owned());
        let login = req
            .login
            .clone()
            .filter(|login| !login.trim().is_empty())
            .unwrap_or_else(|| "local".to_owned());
        let os_platform = req
            .platform
            .clone()
            .unwrap_or_else(|| std::env::consts::OS.to_owned());
        default_target =
            ResolvedToolTarget::new(None, "本机 (Local)", transom_ai::HostProtection::Normal);
        locked_session = Some(LockedSession {
            session_id: req
                .session_id
                .map(|session_id| session_id.to_string())
                .unwrap_or_else(|| "local".to_owned()),
            prompt_ctx: SessionPromptContext {
                host_name,
                login,
                os_platform,
                protection: transom_ai::HostProtection::Normal,
            },
        });
        if let Some(tab_id) = req.tab_id {
            terminal = Some(Arc::new(UiTerminalBridge {
                tab_id,
                event_tx: ctx.event_tx.clone(),
                run_resources: state.ai.run_resources.clone(),
                owner_run_id: Some(req.run_id.clone()),
            }));
        }
    }

    for extra in &req.extra_hosts {
        if bulk_hosts.len() >= MAX_BULK_TARGETS {
            break;
        }
        let sid_str = extra.session_id.to_string();
        if bulk_hosts.iter().any(|h| h.session_id == sid_str) {
            continue;
        }
        let executor: Option<Arc<dyn transom_ai::RemoteExecutor>> = if let Some(managed) =
            state.sessions.get(&extra.tab_id)
            && let Some(remote) = managed.remote.clone()
        {
            Some(Arc::new(SshRemoteExecutor {
                remote,
                tasks: Some(state.ai.managed_tasks.clone()),
                host_label: extra.host_name.clone(),
            }))
        } else if let Some(remote) = state.ai.headless_remotes.get(&extra.session_id) {
            Some(Arc::new(SshRemoteExecutor {
                remote,
                tasks: Some(state.ai.managed_tasks.clone()),
                host_label: extra.host_name.clone(),
            }))
        } else {
            Some(Arc::new(LazyHeadlessRemoteExecutor {
                session_id: extra.session_id,
                host_label: extra.host_name.clone(),
                tasks: Some(state.ai.managed_tasks.clone()),
                connect_ctx: HeadlessConnectContext {
                    session_store: ctx.session_store.clone(),
                    secret_store: ctx.secret_store.clone(),
                    known_hosts: ctx.known_hosts.clone(),
                    headless_remotes: state.ai.headless_remotes.clone(),
                    cancel: cancel.clone(),
                },
            }))
        };
        if let Some(executor) = executor {
            bulk_hosts.push(BulkHostTarget {
                session_id: sid_str,
                host_name: extra.host_name.clone(),
                login: extra.login.clone(),
                protection: extra.protection,
                executor,
            });
        }
    }

    let output_store = state
        .ai
        .output_stores
        .get_or_create(&transom_ai::ConversationId::from(conversation_id));

    let command_timeout = Duration::from_secs(timeout_secs.max(5));
    let mut bridge_deps = app_bridge::AppBridgeDeps::from_controller(
        state,
        ctx,
        req.tab_id,
        command_timeout,
        cancel.clone(),
    );
    bridge_deps.target.scope = scope.clone();
    bridge_deps.target.active_session_id = req.session_id;
    bridge_deps.target.active_connection_id = req
        .tab_id
        .and_then(|tab_id| state.sessions.get(&tab_id))
        .map(|session| session.connection_id);
    bridge_deps.set_owner_run_id(req.run_id.clone());
    bridge_deps.target.goal_id = goal_id;
    bridge_deps.target.conversation_id = Some(conversation_id.to_owned());
    bridge_deps.target.current_turn_entry_id = current_turn_entry_id;
    let subagent_runner: Option<Arc<dyn transom_ai::SubagentRunner>> = subagent_cfg.map(|cfg| {
        Arc::new(subagent::ControllerSubagentRunner {
            parent_run_id: cfg.parent_run_id.to_owned(),
            goal_service: ctx.goals.clone(),
            goal_id: cfg.goal_id,
            goal_context: cfg.goal_context,
            target: cfg.target.clone(),
            fast_target: cfg.fast_target.cloned(),
            memory: cfg.memory.clone(),
            response_language: cfg.response_language,
            execution_mode: cfg.execution_mode.clone(),
            exec_policy_rules: cfg.exec_policy_rules.to_vec(),
            hooks: cfg.hooks.to_vec(),
            approval_scope: cfg.approval_scope.clone(),
            approval_grants: cfg.approval_grants,
            default_target: default_target.clone(),
            app_bridge_deps: bridge_deps.clone(),
            tasks: state.ai.managed_tasks.clone(),
            subagent_histories: state.ai.subagent_histories.clone(),
            run_resources: state.ai.run_resources.clone(),
            event_tx: ctx.event_tx.clone(),
            parent_cancel: cancel.clone(),
        }) as Arc<dyn transom_ai::SubagentRunner>
    });
    let target_resolver = Arc::new(ControllerTargetResolver::new(bridge_deps.clone()));
    let app_bridge: Arc<dyn transom_ai::AppActionBridge> =
        Arc::new(app_bridge::ControllerAppActionBridge::new(bridge_deps));

    ToolRuntimeContext {
        scope: scope.clone(),
        locked_session,
        default_target,
        bulk_hosts,
        output_store,
        command_timeout,
        cancel,
        events,
        snapshot_store: Some(Arc::new(StoreSnapshotBlobStore {
            store: ctx.ai_store.clone(),
        })),
        caps: transom_ai::ToolCapabilities {
            remote_exec,
            remote_fs,
            terminal,
            runtime_inspector,
            forwarder: None,
            memory_writer: Some(Arc::new(StoreMemoryBridge {
                store: ctx.ai_store.clone(),
            })),
            knowledge_searcher: Some(Arc::new(StoreKnowledgeBridge {
                store: ctx.ai_store.clone(),
            })),
            app_bridge: Some(app_bridge),
            subagent_runner,
            skill_loader: Some(Arc::new(StoreSkillLoader {
                store: ctx.ai_store.clone(),
                ai_config: ctx.ai_config.clone(),
            })),
            app_tool_visibility: transom_ai::AppToolVisibility::for_prompt(
                scope,
                &req.prompt,
                None,
            ),
        },
        target_resolver: Some(target_resolver),
    }
}

/// 加载现有对话分支或创建新对话。
///
/// # Errors
/// 会话文件、索引读取失败，或新对话头与索引写入失败时返回
/// [`transom_ai::AiError::StorageFailed`]；调用方必须中止运行，不得静默切换到新对话。
pub(super) async fn prepare_conversation(
    ctx: &ControllerCtx,
    req: &AiPromptRequest,
    scope: &SessionScope,
    model_name: &str,
) -> Result<(String, String, Vec<SessionEntry>), transom_ai::AiError> {
    let store = ctx.ai_store.clone();
    let req = req.clone();
    let scope = scope.clone();
    let model_name = model_name.to_owned();
    tokio::task::spawn_blocking(move || {
        prepare_conversation_blocking(&store, &req, &scope, &model_name)
    })
    .await
    .map_err(|error| transom_ai::AiError::StorageFailed {
        target: "准备 AI 对话任务".to_owned(),
        reason: error.to_string(),
    })?
}

fn prepare_conversation_blocking(
    store: &AiStore,
    req: &AiPromptRequest,
    scope: &SessionScope,
    model_name: &str,
) -> Result<(String, String, Vec<SessionEntry>), transom_ai::AiError> {
    if let Some(conversation_id) = &req.conversation_id {
        let tree = store.load_session_tree(conversation_id).map_err(|err| {
            transom_ai::AiError::StorageFailed {
                target: format!("加载 AI 对话 {conversation_id}"),
                reason: err.to_string(),
            }
        })?;
        let title = store
            .load_index()
            .map_err(|err| transom_ai::AiError::StorageFailed {
                target: "加载 AI 对话索引".to_owned(),
                reason: err.to_string(),
            })?
            .into_iter()
            .find(|item| &item.id == conversation_id)
            .map(|item| item.title)
            .ok_or_else(|| transom_ai::AiError::StorageFailed {
                target: conversation_id.clone(),
                reason: "对话文件存在但索引条目缺失".to_owned(),
            })?;
        let branch = tree.active_branch().into_iter().cloned().collect();
        return Ok((conversation_id.clone(), title, branch));
    }

    let conversation_id = format!("chat-{}", Uuid::new_v4());
    let title = short_title(&req.prompt);
    let header = SessionEntry::new(
        None,
        SessionEntryKind::Header {
            title: title.clone(),
            scope: scope.clone(),
            model_id: model_name.to_owned(),
        },
    );
    store.append_session_entry(&conversation_id, &header)?;
    let summary = ConversationSummary {
        id: conversation_id.clone(),
        title: title.clone(),
        scope: scope.clone(),
        model_id: req.model_id.clone(),
        effort: req.effort.as_deref().and_then(ThinkingEffort::parse),
        updated_at: chrono::Utc::now().to_rfc3339(),
        active_leaf_id: Some(header.id.clone()),
        archived: false,
        acp_session: None,
    };
    if let Err(err) = store.upsert_conversation(summary) {
        let cleanup = store.delete_conversation(&conversation_id);
        let reason = match cleanup {
            Ok(()) => err.to_string(),
            Err(cleanup_err) => {
                format!("{err}; 清理未索引对话文件失败: {cleanup_err}")
            }
        };
        return Err(transom_ai::AiError::StorageFailed {
            target: conversation_id,
            reason,
        });
    }
    Ok((conversation_id, title, vec![header]))
}

fn short_title(prompt: &str) -> String {
    let trimmed = prompt.trim();
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(36).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else if head.is_empty() {
        "新对话".to_owned()
    } else {
        head
    }
}

pub(super) async fn emit_run_error(
    ctx: &ControllerCtx,
    run_id: String,
    conversation_id: String,
    error: String,
) {
    if let Err(err) = ctx
        .event_tx
        .send_async(AppEvent::Ai(Box::new(AiAppEvent::RunFinished {
            run_id,
            conversation_id,
            error: Some(error),
            cancelled: false,
            paused: false,
        })))
        .await
    {
        log::warn!("发送 AI 运行错误事件失败: {err}");
    }
}
