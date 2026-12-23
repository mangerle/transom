//! 内联提示条：薄包装 `gpui-kit` 的 [`Alert`]，统一成功、错误、警告三种语义。
//!
//! 设计原理（Why）：设置/密钥/身份等页面共用同一套内联提示，底层直接复用
//! `Alert` 获取主题着色、`Role::Alert` 无障碍语义与标准图标，不再手拼容器。
//!
//! 代价与局限：不包含标题/详情两段式布局；监控 OOM 告警这类结构化提示仍由
//! 页面自行组装。

use crate::palette::Palette;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::*;

/// 提示条语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Success,
    Error,
    Warning,
}

/// 渲染一条内联提示。
pub fn notice(kind: NoticeKind, message: impl Into<SharedString>, _p: &Palette) -> AnyElement {
    let message = message.into();
    let alert = match kind {
        NoticeKind::Success => Alert::success("transom-notice-success", message),
        NoticeKind::Error => Alert::error("transom-notice-error", message),
        NoticeKind::Warning => Alert::warning("transom-notice-warning", message),
    };
    alert.small().into_any_element()
}
