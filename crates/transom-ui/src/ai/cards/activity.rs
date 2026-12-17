//! 消息流运行中活动指示器：正常模式使用 Spinner，减少动态效果模式降级为静态圆点。

use gpui_kit::component::Sizable as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::*;

use crate::theme::tokens::space;

/// 渲染运行中活动指示器。
///
/// 设计原理（Why）：GPUI 动画在减少动态效果下会停止请求新帧，但旋转图标仍保留
/// 一个固定角度的静态帧；显式替换为静态圆点可避免“冻结的加载图标”造成误解。
pub(in crate::app::ai) fn activity_indicator(
    reduce_motion: bool,
    small: bool,
    color: Hsla,
) -> AnyElement {
    if reduce_motion {
        let size = rems(static_indicator_rem(small));
        return div()
            .w(size)
            .h(size)
            .rounded_full()
            .bg(color.opacity(0.8))
            .into_any_element();
    }
    if small {
        Spinner::new().small().color(color).into_any_element()
    } else {
        Spinner::new().xsmall().color(color).into_any_element()
    }
}

fn static_indicator_rem(small: bool) -> f32 {
    if small { space::SM } else { space::COMPACT }
}

#[cfg(test)]
mod tests {
    use super::static_indicator_rem;

    #[test]
    fn static_indicator_sizes_follow_spacing_tokens() {
        let small = static_indicator_rem(true);
        let compact = static_indicator_rem(false);
        assert!(small > compact);
        assert!(small > 0.0);
    }
}
