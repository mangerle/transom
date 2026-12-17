//! AI 运行级控制资源注册表。
//!
//! 设计原理（Why）：
//! - 取消令牌、Steer 队列、审批、终端接管与反向 UI 请求都属于一次运行；
//! - 将这些资源集中归档后，正常结束、取消、持久化失败和任务 panic 都可以走同一个
//!   清理入口，避免各路径分别维护删除逻辑而遗漏；
//! - 注册表使用短临界区同步锁，只保存轻量通道与取消令牌，不跨 `await` 持有。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use transom_ai::ApprovalRequestId;
use transom_core::AiApprovalDecision;

/// AI 运行级控制资源的线程安全注册表。
#[derive(Clone, Default)]
pub(in crate::controller) struct AiRunResources {
    inner: Arc<Mutex<RunResourceTable>>,
}

/// 单个运行资源的 RAII 清理守卫。
///
/// 即使事件泵 panic 或被提前丢弃，守卫析构也会移除该运行的等待通道与取消状态。
pub(in crate::controller) struct RunResourceGuard {
    resources: AiRunResources,
    owner: String,
    finished: bool,
}

#[derive(Default)]
struct RunResourceTable {
    next_generation: u64,
    runs: HashMap<String, RunControl>,
    /// 同一对话同一时刻只允许一个活动运行写入会话树与目标统计。
    conversation_leases: HashMap<String, String>,
    approvals: HashMap<ApprovalRequestId, OwnedSender<AiApprovalDecision>>,
    handoffs: HashMap<String, OwnedSender<Result<Option<String>, ()>>>,
    terminal_requests: HashMap<String, OwnedSender<Option<String>>>,
    app_action_requests: HashMap<String, OwnedSender<Result<String, String>>>,
}

struct RunControl {
    generation: u64,
    conversation_id: Option<String>,
    cancel: CancellationToken,
    steer_queue: Arc<Mutex<VecDeque<String>>>,
}

/// 运行注册失败原因。
pub(in crate::controller) enum RunRegistrationError {
    DuplicateRunId,
    ConversationBusy,
}

struct OwnedSender<T> {
    owner: Option<String>,
    generation: u64,
    sender: oneshot::Sender<T>,
}

impl AiRunResources {
    /// 为指定运行创建清理守卫；调用方必须先注册或明确拥有该运行 ID。
    pub(in crate::controller) fn guard(&self, owner: impl Into<String>) -> RunResourceGuard {
        RunResourceGuard {
            resources: self.clone(),
            owner: owner.into(),
            finished: false,
        }
    }

    /// 注册一个新运行；同一 ID 已存在时拒绝覆盖。
    #[cfg(test)]
    pub(in crate::controller) fn register_run(
        &self,
        run_id: &str,
        cancel: CancellationToken,
        steer_queue: Arc<Mutex<VecDeque<String>>>,
    ) -> bool {
        self.register_run_inner(run_id, None, cancel, steer_queue)
            .is_ok()
    }

    /// 注册新运行并获取对话级单写者租约。
    pub(in crate::controller) fn register_conversation_run(
        &self,
        run_id: &str,
        conversation_id: &str,
        cancel: CancellationToken,
        steer_queue: Arc<Mutex<VecDeque<String>>>,
    ) -> Result<(), RunRegistrationError> {
        self.register_run_inner(
            run_id,
            Some(conversation_id.to_owned()),
            cancel,
            steer_queue,
        )
    }

    fn register_run_inner(
        &self,
        run_id: &str,
        conversation_id: Option<String>,
        cancel: CancellationToken,
        steer_queue: Arc<Mutex<VecDeque<String>>>,
    ) -> Result<(), RunRegistrationError> {
        let mut table = self.inner.lock();
        if table.runs.contains_key(run_id) {
            return Err(RunRegistrationError::DuplicateRunId);
        }
        if let Some(conversation_id) = conversation_id.as_deref()
            && table.conversation_leases.contains_key(conversation_id)
        {
            return Err(RunRegistrationError::ConversationBusy);
        }
        let generation = table.next_generation.saturating_add(1);
        table.next_generation = generation;
        if let Some(conversation_id) = &conversation_id {
            table
                .conversation_leases
                .insert(conversation_id.clone(), run_id.to_owned());
        }
        table.runs.insert(
            run_id.to_owned(),
            RunControl {
                generation,
                conversation_id,
                cancel,
                steer_queue,
            },
        );
        Ok(())
    }

    /// 查询对话当前活动运行 ID（用于状态断言与测试）。
    #[cfg(test)]
    pub(in crate::controller) fn active_run_for_conversation(
        &self,
        conversation_id: &str,
    ) -> Option<String> {
        self.inner
            .lock()
            .conversation_leases
            .get(conversation_id)
            .cloned()
    }

    /// 判断指定运行是否仍登记为活动运行。
    pub(in crate::controller) fn is_run_active(&self, run_id: &str) -> bool {
        self.inner.lock().runs.contains_key(run_id)
    }

    /// 返回指定运行当前的世代号；不存在的运行返回 0。
    pub(in crate::controller) fn generation_for(&self, run_id: &str) -> u64 {
        self.inner
            .lock()
            .runs
            .get(run_id)
            .map(|run| run.generation)
            .unwrap_or(0)
    }

    /// 取消指定运行；运行不存在时返回 `false`。
    pub(in crate::controller) fn cancel_run(&self, run_id: &str) -> bool {
        let cancel = self
            .inner
            .lock()
            .runs
            .get(run_id)
            .map(|run| run.cancel.clone());
        let Some(cancel) = cancel else {
            return false;
        };
        cancel.cancel();
        true
    }

    /// 向指定运行追加一条中途引导；目标不存在或消息为空时返回 `false`。
    pub(in crate::controller) fn steer_run(&self, run_id: &str, message: &str) -> bool {
        let queue = self
            .inner
            .lock()
            .runs
            .get(run_id)
            .map(|run| run.steer_queue.clone());
        let Some(queue) = queue else {
            return false;
        };
        let message = message.trim();
        if message.is_empty() {
            return false;
        }
        queue.lock().push_back(message.to_owned());
        true
    }

    /// 登记运行级审批通道，并绑定请求所属运行世代。
    pub(in crate::controller) fn register_approval(
        &self,
        owner: Option<&str>,
        run_generation: u64,
        request_id: ApprovalRequestId,
        sender: oneshot::Sender<AiApprovalDecision>,
    ) {
        self.inner.lock().approvals.insert(
            request_id,
            OwnedSender {
                owner: owner.map(str::to_owned),
                generation: run_generation,
                sender,
            },
        );
    }

    /// 按请求 ID 与运行世代取出审批通道；世代不匹配或请求已清理时返回 `None`。
    pub(in crate::controller) fn take_approval(
        &self,
        request_id: &ApprovalRequestId,
        run_generation: u64,
    ) -> Option<oneshot::Sender<AiApprovalDecision>> {
        let mut table = self.inner.lock();
        if table
            .approvals
            .get(request_id)
            .is_some_and(|entry| entry.generation != run_generation)
        {
            log::warn!("拒绝旧运行世代提交的审批响应（request_id: {request_id:?}）");
            return None;
        }
        table.approvals.remove(request_id).map(|entry| entry.sender)
    }

    /// 无条件移除审批通道，用于超时或取消后的资源清理。
    pub(in crate::controller) fn remove_approval(
        &self,
        request_id: &ApprovalRequestId,
    ) -> Option<oneshot::Sender<AiApprovalDecision>> {
        self.inner
            .lock()
            .approvals
            .remove(request_id)
            .map(|entry| entry.sender)
    }

    /// 登记终端手动接管通道。
    pub(in crate::controller) fn register_handoff(
        &self,
        run_id: &str,
        sender: oneshot::Sender<Result<Option<String>, ()>>,
    ) {
        self.inner.lock().handoffs.insert(
            run_id.to_owned(),
            OwnedSender {
                owner: Some(run_id.to_owned()),
                generation: 0,
                sender,
            },
        );
    }

    /// 取出终端手动接管通道。
    pub(in crate::controller) fn take_handoff(
        &self,
        run_id: &str,
    ) -> Option<oneshot::Sender<Result<Option<String>, ()>>> {
        self.inner
            .lock()
            .handoffs
            .remove(run_id)
            .map(|entry| entry.sender)
    }

    /// 登记终端上下文反向请求。
    pub(in crate::controller) fn register_terminal_request(
        &self,
        owner: Option<&str>,
        request_id: String,
        sender: oneshot::Sender<Option<String>>,
    ) {
        self.inner.lock().terminal_requests.insert(
            request_id,
            OwnedSender {
                owner: owner.map(str::to_owned),
                generation: 0,
                sender,
            },
        );
    }

    /// 取出终端上下文反向请求。
    pub(in crate::controller) fn take_terminal_request(
        &self,
        request_id: &str,
    ) -> Option<oneshot::Sender<Option<String>>> {
        self.inner
            .lock()
            .terminal_requests
            .remove(request_id)
            .map(|entry| entry.sender)
    }

    /// 登记软件动作反向请求。
    pub(in crate::controller) fn register_app_action_request(
        &self,
        owner: Option<&str>,
        request_id: String,
        sender: oneshot::Sender<Result<String, String>>,
    ) {
        self.inner.lock().app_action_requests.insert(
            request_id,
            OwnedSender {
                owner: owner.map(str::to_owned),
                generation: 0,
                sender,
            },
        );
    }

    /// 取出软件动作反向请求。
    pub(in crate::controller) fn take_app_action_request(
        &self,
        request_id: &str,
    ) -> Option<oneshot::Sender<Result<String, String>>> {
        self.inner
            .lock()
            .app_action_requests
            .remove(request_id)
            .map(|entry| entry.sender)
    }

    /// 清理指定运行及其全部等待资源，返回清理的请求数量。
    pub(in crate::controller) fn finish_owner(&self, owner: &str) -> usize {
        let mut table = self.inner.lock();
        if let Some(control) = table.runs.remove(owner)
            && let Some(conversation_id) = control.conversation_id
            && table
                .conversation_leases
                .get(&conversation_id)
                .is_some_and(|active| active == owner)
        {
            table.conversation_leases.remove(&conversation_id);
        }
        table
            .conversation_leases
            .retain(|_, active| active != owner);
        let approvals_before = table.approvals.len();
        table
            .approvals
            .retain(|_, entry| entry.owner.as_deref() != Some(owner));
        let handoffs_before = table.handoffs.len();
        table
            .handoffs
            .retain(|_, entry| entry.owner.as_deref() != Some(owner));
        let terminals_before = table.terminal_requests.len();
        table
            .terminal_requests
            .retain(|_, entry| entry.owner.as_deref() != Some(owner));
        let app_actions_before = table.app_action_requests.len();
        table
            .app_action_requests
            .retain(|_, entry| entry.owner.as_deref() != Some(owner));
        (approvals_before - table.approvals.len())
            + (handoffs_before - table.handoffs.len())
            + (terminals_before - table.terminal_requests.len())
            + (app_actions_before - table.app_action_requests.len())
    }

    /// 取消全部运行，但不立即丢弃等待通道；运行任务仍需观察取消并自行收尾。
    pub(in crate::controller) fn cancel_all_runs(&self) {
        let cancels = self
            .inner
            .lock()
            .runs
            .values()
            .map(|run| run.cancel.clone())
            .collect::<Vec<_>>();
        for cancel in cancels {
            cancel.cancel();
        }
    }

    /// 清理全部运行与等待资源，供停机收尾使用。
    pub(in crate::controller) fn clear(&self) {
        *self.inner.lock() = RunResourceTable::default();
    }
}

impl RunResourceGuard {
    /// 主动完成清理；重复调用不会再次扫描资源表。
    pub(in crate::controller) fn finish(&mut self) {
        if !self.finished {
            self.resources.finish_owner(&self.owner);
            self.finished = true;
        }
    }
}

impl Drop for RunResourceGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use tokio::sync::oneshot;
    use tokio_util::sync::CancellationToken;
    use transom_ai::ApprovalRequestId;

    use super::AiRunResources;

    #[test]
    fn finish_owner_cleans_every_run_scoped_channel_only() {
        let resources = AiRunResources::default();
        let cancel = CancellationToken::new();
        let queue = std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new()));
        assert!(resources.register_run("run-1", cancel.clone(), queue));

        let (approval_tx, _approval_rx) = oneshot::channel();
        let approval_id = ApprovalRequestId::from("approval-1");
        resources.register_approval(Some("run-1"), 1, approval_id.clone(), approval_tx);

        let (handoff_tx, _handoff_rx) = oneshot::channel();
        resources.register_handoff("run-1", handoff_tx);

        let (terminal_tx, _terminal_rx) = oneshot::channel();
        resources.register_terminal_request(Some("run-1"), "terminal-1".to_owned(), terminal_tx);

        let (action_tx, _action_rx) = oneshot::channel();
        resources.register_app_action_request(Some("run-1"), "action-1".to_owned(), action_tx);

        let (other_tx, _other_rx) = oneshot::channel();
        resources.register_approval(
            Some("run-2"),
            2,
            ApprovalRequestId::from("approval-2"),
            other_tx,
        );

        assert_eq!(resources.finish_owner("run-1"), 4);
        assert!(!resources.cancel_run("run-1"));
        assert!(resources.take_approval(&approval_id, 1).is_none());
        assert!(resources.take_handoff("run-1").is_none());
        assert!(resources.take_terminal_request("terminal-1").is_none());
        assert!(resources.take_app_action_request("action-1").is_none());
        assert!(
            resources
                .take_approval(&ApprovalRequestId::from("approval-2"), 2)
                .is_some()
        );
    }

    #[test]
    fn cancel_and_steer_target_the_registered_run() {
        let resources = AiRunResources::default();
        let cancel = CancellationToken::new();
        let queue = std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new()));
        assert!(resources.register_run("run-1", cancel.clone(), queue.clone()));
        assert!(resources.steer_run("run-1", "继续检查日志"));
        assert_eq!(queue.lock().len(), 1);
        assert!(resources.cancel_run("run-1"));
        assert!(cancel.is_cancelled());
        assert!(!resources.steer_run("missing", "忽略"));
        assert!(!resources.register_run(
            "run-1",
            CancellationToken::new(),
            std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ));
    }

    #[test]
    fn guard_drop_cleans_resources_even_without_explicit_finish() {
        let resources = AiRunResources::default();
        let cancel = CancellationToken::new();
        assert!(resources.register_run(
            "run-1",
            cancel,
            std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new())),
        ));
        let (tx, _rx) = oneshot::channel();
        resources.register_terminal_request(Some("run-1"), "request-1".to_owned(), tx);

        {
            let _guard = resources.guard("run-1");
        }

        assert!(!resources.cancel_run("run-1"));
        assert!(resources.take_terminal_request("request-1").is_none());
    }

    #[test]
    fn stale_run_generation_cannot_take_approval_channel() {
        let resources = AiRunResources::default();
        let cancel = CancellationToken::new();
        let queue = std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new()));
        assert!(resources.register_run("run-1", cancel, queue));
        let generation = resources.generation_for("run-1");
        assert!(generation > 0);
        let (tx, _rx) = oneshot::channel();
        let id = ApprovalRequestId::from("approval-gen");
        resources.register_approval(Some("run-1"), generation, id.clone(), tx);
        assert!(resources.take_approval(&id, generation + 1).is_none());
        assert!(resources.take_approval(&id, generation).is_some());
    }
    #[test]
    fn conversation_lease_blocks_concurrent_run_and_releases_on_finish() {
        use super::RunRegistrationError;
        let resources = AiRunResources::default();
        let queue = || std::sync::Arc::new(Mutex::new(std::collections::VecDeque::new()));
        assert!(
            resources
                .register_conversation_run("run-1", "conv-1", CancellationToken::new(), queue(),)
                .is_ok()
        );
        assert_eq!(
            resources.active_run_for_conversation("conv-1").as_deref(),
            Some("run-1")
        );
        assert!(matches!(
            resources.register_conversation_run(
                "run-2",
                "conv-1",
                CancellationToken::new(),
                queue(),
            ),
            Err(RunRegistrationError::ConversationBusy)
        ));
        assert!(
            resources
                .register_conversation_run("run-3", "conv-2", CancellationToken::new(), queue(),)
                .is_ok()
        );
        resources.finish_owner("run-1");
        assert_eq!(resources.active_run_for_conversation("conv-1"), None);
        assert!(
            resources
                .register_conversation_run("run-4", "conv-1", CancellationToken::new(), queue(),)
                .is_ok()
        );
    }
}
