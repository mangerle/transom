//! 用户消息投递状态的短暂视觉徽标渲染。

use gpui_kit::base::h_flex;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::app::ai::activity::activity_indicator;
use crate::app::ai::state::UserMessageDelivery;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 根据投递状态渲染用户消息旁的状态徽标；历史消息或已清除状态返回 `None`。
pub(in crate::app::ai) fn render_user_delivery_badge(
    delivery: UserMessageDelivery,
    reduce_motion: bool,
    p: &Palette,
) -> Option<AnyElement> {
    let el: Option<AnyElement> = match delivery {
        UserMessageDelivery::None => None,
        UserMessageDelivery::Submitted => Some(
            h_flex()
                .gap(rems(space::XXS))
                .items_center()
                .child(
                    div()
                        .w(rems(space::COMPACT))
                        .h(rems(space::COMPACT))
                        .rounded_full()
                        .bg(p.text.disabled),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.msg_status_submitted").to_string()),
                )
                .into_any_element(),
        ),
        UserMessageDelivery::Accepted => Some(
            h_flex()
                .gap(rems(space::XXS))
                .items_center()
                .child(
                    div()
                        .text_color(p.success)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHECK)).small()),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.msg_status_accepted").to_string()),
                )
                .into_any_element(),
        ),
        UserMessageDelivery::Running => Some(
            h_flex()
                .gap(rems(space::XXS))
                .items_center()
                .child(activity_indicator(reduce_motion, false, p.primary))
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.msg_status_running").to_string()),
                )
                .into_any_element(),
        ),
        UserMessageDelivery::Unknown => Some(
            h_flex()
                .gap(rems(space::XXS))
                .items_center()
                .child(
                    div()
                        .text_color(p.warning)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::WARNING)).small()),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.warning)
                        .child(rust_i18n::t!("ai.msg_status_unknown").to_string()),
                )
                .into_any_element(),
        ),
    };
    el
}
