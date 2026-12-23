//! 状态点、状态徽标与通用进度条。

use crate::palette::Palette;
use crate::tokens::space;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;

/// 纯文本状态徽标：复用组件库 [`Tag`]，语义色淡底与文字。
pub fn status_badge(label: impl Into<SharedString>, color: Hsla, p: &Palette) -> AnyElement {
    Tag::custom(color.opacity(0.12), color, transparent_black())
        .small()
        .rounded(p.radius.sm)
        .child(label.into())
        .into_any_element()
}

/// 无 tooltip 的状态圆点：列表行、标签与徽标内的纯装饰点。
///
/// 尺寸走 `space::SM` 令牌；此前各页面分别写 6/7/8px，密度切换与并排对齐
/// 都会漂移。
pub fn status_dot_bare(color: Hsla) -> Div {
    div()
        .size(rems(space::SM))
        .rounded_full()
        .flex_none()
        .bg(color)
}

/// 状态圆点：用于会话行尾的拨测状态。
pub fn status_dot(
    id: impl Into<ElementId>,
    color: Hsla,
    tooltip: impl Into<SharedString>,
) -> AnyElement {
    let tooltip = tooltip.into();
    div()
        .id(id.into())
        .flex_none()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(status_dot_bare(color))
        .into_any_element()
}

/// 通用 4px 进度条：复用组件库 [`Progress`]，拉取、构建、导入导出共用。
pub fn progress_bar(fraction: f32, color: Hsla, _p: &Palette) -> AnyElement {
    let percent = if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, 1.0) * 100.0
    };
    Progress::new("transom-progress")
        .xsmall()
        .color(color)
        .value(percent)
        .into_any_element()
}
