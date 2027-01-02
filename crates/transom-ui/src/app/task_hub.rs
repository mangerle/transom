//! 后台常驻任务与面板事件订阅的聚合容器。
//!
//! 设计原理（Why）：任务句柄与订阅必须被持有到窗口退出，否则会在下一帧被
//! 静默取消。按职责拆成两组：
//! - [`BackgroundTasks`]：可被替换/取消的异步任务（采样、同步）；
//! - [`PanelSubscriptions`]：实体事件订阅（面板发意图、外壳在此接收）。
//!
//! 两者的生命周期语义不同：任务可以被“顶掉”，订阅必须一直存活到实体销毁。
//!
//! # 代价与局限
//! 容器仍由外壳统一持有；某个任务真正属于哪个领域，需要在新增时判断并
//! 写进对应分组，而不是继续平铺字段。

use gpui_kit::{Subscription, Task};
use std::collections::{HashMap, VecDeque};
use transom_core::SessionId;

/// 可替换的后台任务。
pub(crate) struct BackgroundTasks {
    pub(crate) probe_expiry: HashMap<SessionId, Task<()>>,
    pub(crate) monitor: Option<Task<()>>,
    pub(crate) git_sync: Option<Task<()>>,
    pub(crate) sync_history_load: Option<Task<()>>,
    /// 首帧稳定后的升级确认任务：延迟执行，避免把"窗口刚创建"误判为健康运行。
    pub(crate) update_confirm: Option<Task<()>>,
    /// Toast 自动关闭任务；有界保留最近任务，窗口关闭时统一取消。
    pub(crate) toast_tasks: VecDeque<(u64, Task<()>)>,
    /// 底栏一次性状态提示自动清空任务；新提示会替换旧任务从而取消旧定时。
    pub(crate) status_clear: Option<Task<()>>,
}

impl BackgroundTasks {
    fn new() -> Self {
        Self {
            probe_expiry: HashMap::new(),
            monitor: None,
            git_sync: None,
            sync_history_load: None,
            update_confirm: None,
            toast_tasks: VecDeque::with_capacity(32),
            status_clear: None,
        }
    }
}

/// 实体事件订阅：面板发意图、外壳在此持有订阅并处理。
pub(crate) struct PanelSubscriptions {
    pub(crate) sftp: HashMap<transom_core::TabId, Subscription>,
    pub(crate) editor: Option<Subscription>,
    pub(crate) monitor: Option<Subscription>,
    pub(crate) forward: HashMap<transom_core::TabId, Subscription>,
    /// 会话侧栏发往外壳的意图事件：侧栏是单例实体。
    pub(crate) session_sidebar: Option<Subscription>,
    /// 云同步视图发往外壳的意图事件：单例实体。
    pub(crate) cloud_sync: Option<Subscription>,
    /// 窗口级更新实体：安装完成后的重启意图由外壳接收。
    pub(crate) update: Option<Subscription>,
    pub(crate) settings: Option<Subscription>,
    /// 会话表单：保存落目录与删除会话由外壳处理。
    pub(crate) session_form: Option<Subscription>,
    pub(crate) known_hosts: Option<Subscription>,
    /// 连接确认弹窗：凭据暂存与剪贴板授权由外壳处理。
    pub(crate) connection_prompts: Option<Subscription>,
    /// 密钥向导：状态栏提示与命令发送失败由外壳处理。
    pub(crate) key_wizard: Option<Subscription>,
    /// 备份弹窗结果：目录合并与状态栏提示由外壳处理。
    pub(crate) backup: Option<Subscription>,
    /// 审计查看器：状态栏提示、错误与“打开设置”意图由外壳处理。
    pub(crate) audit_viewer: Option<Subscription>,
    /// 会话回放弹窗：打开播放器、终端回放与外部文件选择由外壳处理。
    pub(crate) replay: Option<Subscription>,
    pub(crate) diff_viewer: Option<Subscription>,
    /// 订阅本身即生命周期守卫，无需读取。
    pub(crate) _status_metrics: Option<Subscription>,
    pub(crate) _git_focus: Option<Subscription>,
    pub(crate) ai_panel: Option<Subscription>,
}

impl PanelSubscriptions {
    fn new() -> Self {
        Self {
            sftp: HashMap::new(),
            editor: None,
            monitor: None,
            forward: HashMap::new(),
            session_sidebar: None,
            cloud_sync: None,
            update: None,
            settings: None,
            session_form: None,
            known_hosts: None,
            connection_prompts: None,
            key_wizard: None,
            backup: None,
            audit_viewer: None,
            replay: None,
            diff_viewer: None,
            _status_metrics: None,
            _git_focus: None,
            ai_panel: None,
        }
    }

}

/// 聚合应用外壳持有的全部后台异步任务与事件订阅。
pub(crate) struct TaskHub {
    pub(crate) background: BackgroundTasks,
    pub(crate) subscriptions: PanelSubscriptions,
    pub(crate) _appearance_subscription: Subscription,
    pub(crate) _event: Task<()>,
}

impl TaskHub {
    /// 构造新的任务聚合容器。
    pub(crate) fn new(appearance_subscription: Subscription, event: Task<()>) -> Self {
        Self {
            background: BackgroundTasks::new(),
            subscriptions: PanelSubscriptions::new(),
            _appearance_subscription: appearance_subscription,
            _event: event,
        }
    }
}
