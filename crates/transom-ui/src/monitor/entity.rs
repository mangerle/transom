//! 监控面板实体：拥有监控状态与全部渲染，跨域动作以事件上报外壳。
//!
//! # 设计原理（Why）
//! - 监控是窗口级面板，生命周期与窗口一致，因此独立成 `Entity<MonitorView>`，
//!   而不是把状态平铺在外壳里。这样统计/进程样本刷新只通知本实体，外壳不再
//!   因为一次采样而整棵树重建；
//! - 外壳在数据变更点把统计快照注入本实体（`set_stats`），面板渲染只读自身
//!   状态；触发采样、激活标签、停靠为抽屉等需要窗口或跨域协调的动作，统一
//!   以 [`super::MonitorPanelEvent`] 上报，事件自带全部数据；
//! - 面板不持有外壳句柄，外壳只在创建时订阅一次事件，双向强引用成环的问题
//!   从结构上消失。
//!
//! # 代价与局限
//! 跨域动作多一次事件派发与外壳消费；事件处理阶段面板仍被租借，外壳因此
//! 不得回读本实体，需要窗口的动作一律排进 `window_requests`，由
//! 渲染期统一执行。

use super::types::MonitorState;
use crate::palette::Palette;
use gpui_kit::*;
use transom_core::{MonitorSettings, TabId};

/// 主机监控抽屉与全屏看板的面板实体。
pub(crate) struct MonitorView {
    /// 面板自身状态：折叠、采样档位、进程快照与筛选框。
    pub(crate) state: MonitorState,
    /// 活动标签的统计快照：外壳在采样事件到达时注入。
    stats: Option<transom_core::SystemStats>,
}

impl EventEmitter<super::MonitorPanelEvent> for MonitorView {}

impl MonitorView {
    /// 创建面板实体；筛选输入框等子实体在这里一并建立。
    pub(crate) fn new(
        window: &mut Window,
        settings: &MonitorSettings,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: MonitorState::new(window, settings, cx),
            stats: None,
        }
    }

    /// 接收外壳推送的统计快照；采样事件到达时调用。
    pub(crate) fn set_stats(&mut self, stats: Option<transom_core::SystemStats>) {
        self.stats = stats;
    }

    /// 面板是否展开。
    pub(crate) fn is_open(&self) -> bool {
        self.state.open
    }

    /// 当前抽屉宽度（像素）。
    pub(crate) fn drawer_width(&self) -> f32 {
        self.state.drawer_width
    }

    /// 写回抽屉宽度：拖拽调整与设置页共用这一入口。
    ///
    /// 这里对应"宽度已经生效"的场景（拖动分隔条、外部同步），因此同时清掉
    /// 待生效目标，避免下一次渲染继续按旧请求排版。
    pub(crate) fn set_drawer_width(&mut self, width: f32) {
        self.state.drawer_width = width;
        self.state.pending_drawer_width = None;
    }

    /// 面板内按钮发起的宽度切换：记下目标，等分栏在下一帧落地。
    ///
    /// 与 [`Self::set_drawer_width`] 分开是因为目标宽度在当帧还改不动
    /// `ResizableState`：若把它当成"已生效宽度"，同一帧的实测值回写会立刻
    /// 覆盖它，按钮点了没有效果。
    pub(crate) fn request_drawer_width(&mut self, width: f32) {
        self.state.drawer_width = width;
        self.state.pending_drawer_width = Some(width);
    }

    /// 尚未在分栏里生效的目标宽度。
    pub(crate) fn pending_drawer_width(&self) -> Option<f32> {
        self.state.pending_drawer_width
    }

    /// 外壳完成一次分栏调整后回写实际宽度。
    ///
    /// 无论目标是否被尺寸区间收敛，都视为本轮请求已经处理完毕：继续挂着
    /// 待生效目标会让下一帧反复按一个达不到的宽度排版。
    pub(crate) fn adopt_drawer_width(&mut self, width: f32) {
        self.state.drawer_width = width;
        self.state.pending_drawer_width = None;
    }

    /// 记录一次"由拖动产生、尚未落盘"的宽度变化。
    pub(crate) fn mark_drawer_width_dirty(&mut self, width: f32) {
        self.state.drawer_width = width;
        self.state.drawer_width_dirty = true;
    }

    /// 是否存在尚未落盘的拖动宽度。
    pub(crate) fn drawer_width_dirty(&self) -> bool {
        self.state.drawer_width_dirty
    }

    /// 落盘完成后清除脏标记。
    pub(crate) fn clear_drawer_width_dirty(&mut self) {
        self.state.drawer_width_dirty = false;
    }

    /// 采样档位；设置页读取当前值。
    pub(crate) fn interval_mode(&self) -> super::types::SampleIntervalMode {
        self.state.interval_mode
    }

    /// 点击表头列切换排序：换列从降序开始，同列翻转方向。
    ///
    /// 排序只在本地重排已采样的进程快照，不触发重新采样。
    pub(crate) fn toggle_process_sort(
        &mut self,
        sort: transom_core::ProcessSort,
        cx: &mut Context<Self>,
    ) {
        if self.state.sort == sort {
            self.state.sort_ascending = !self.state.sort_ascending;
        } else {
            self.state.sort = sort;
            self.state.sort_ascending = false;
        }
        cx.notify();
    }

    /// 打开或关闭抽屉；关闭时清空进程快照，避免下次打开闪一帧旧数据。
    pub(crate) fn set_open(&mut self, open: bool) {
        self.state.open = open;
        if !open {
            self.state.processes = std::rc::Rc::new(Vec::new());
            self.state.process_revision = self.state.process_revision.wrapping_add(1);
            self.state.process_order_cache = None;
            self.state.process_total = 0;
            // 抽屉关闭会移除分栏槽位，未落地的宽度请求随之作废。
            self.state.pending_drawer_width = None;
        }
    }

    /// 切换采样档位，返回是否真的发生变化（用于决定是否重启轮询任务）。
    pub(crate) fn set_interval_mode(&mut self, mode: super::types::SampleIntervalMode) -> bool {
        if self.state.interval_mode == mode {
            return false;
        }
        self.state.interval_mode = mode;
        true
    }

    /// 记录一轮统计样本。
    pub(crate) fn record_stats(&mut self, tab_id: TabId, stats: &transom_core::SystemStats) {
        self.state.record_stats(tab_id, stats);
    }

    /// 进程明细采样落地；总数同步取明细条数。
    pub(crate) fn set_processes(&mut self, processes: Vec<transom_core::ProcessInfo>) {
        self.state.process_total = u32::try_from(processes.len()).unwrap_or(u32::MAX);
        self.state.processes = std::rc::Rc::new(processes);
        self.state.process_revision = self.state.process_revision.wrapping_add(1);
        self.state.process_order_cache = None;
        self.state.error = None;
    }

    /// 折叠态只回填总数。
    pub(crate) fn set_process_total(&mut self, count: u32) {
        self.state.process_total = count;
        self.state.error = None;
    }

    /// 写入面板错误提示；`None` 表示清除。
    pub(crate) fn set_error(&mut self, error: Option<String>) {
        self.state.error = error;
    }

    /// 切换某个板块的折叠态，返回进程卡片是否由折叠变为展开。
    pub(crate) fn toggle_collapse(&mut self, section: &str) -> bool {
        let collapse = &mut self.state.collapse;
        match section {
            "cpu" => collapse.cpu = !collapse.cpu,
            "memory" => collapse.memory = !collapse.memory,
            "disk" => collapse.disk = !collapse.disk,
            "network" => collapse.network = !collapse.network,
            "ports" => collapse.ports = !collapse.ports,
            "services" => collapse.services = !collapse.services,
            "processes" => {
                collapse.processes = !collapse.processes;
                if !collapse.processes {
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    /// 进程卡片是否折叠（决定采样走总数还是明细）。
    pub(crate) fn processes_collapsed(&self) -> bool {
        self.state.collapse.processes
    }

    /// 各板块折叠态快照，供设置页同步展开开关。
    pub(crate) fn collapse_snapshot(&self) -> super::types::MonitorSectionCollapse {
        self.state.collapse
    }

    /// 在监视目标切换时清空走势与错误：曲线不能跨主机残留。
    pub(crate) fn reset_history(&mut self) {
        self.state.history_tab = None;
        self.state.error = None;
    }

    /// 当前统计快照。
    pub(crate) fn stats(&self) -> Option<&transom_core::SystemStats> {
        self.stats.as_ref()
    }
}

impl Render for MonitorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::from(cx);
        self.render_monitor_panel(window, cx, &p)
    }
}
