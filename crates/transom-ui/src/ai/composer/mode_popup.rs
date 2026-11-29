//! AI 执行模式选择弹层。
//!
//! 单独成文件是因为它从 `popups` 里搬出来时长描述已经撑到 500 行上限：
//! 四项模式的图标、标题与一行中文说明各自成行，是最占空间的一块渲染。

use crate::palette::Palette;
use crate::theme::tokens::{space, typography};
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::*;
use transom_ai_contracts::ExecutionMode;
use transom_ui_icons::{AppIcon, AppIconElement, CustomIcon, UiIcon};

/// 渲染执行模式选择弹层。
pub(in crate::app::ai) fn render_mode_popup(
    current: ExecutionMode,
    p: &Palette,
    on_select: impl Fn(ExecutionMode, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let modes = [
        (
            ExecutionMode::Manual,
            AppIcon::Ui(UiIcon::LOCKED),
            rust_i18n::t!("ai.mode_manual_desc").to_string(),
        ),
        (
            ExecutionMode::SafeReadAuto,
            AppIcon::Ui(UiIcon::SHOW),
            rust_i18n::t!("ai.mode_safe_read_desc").to_string(),
        ),
        (
            ExecutionMode::Auto,
            AppIcon::Ui(UiIcon::LIGHTNING),
            rust_i18n::t!("ai.mode_auto_desc").to_string(),
        ),
        (
            ExecutionMode::AllowAll,
            AppIcon::Custom(CustomIcon::SHIELD_CHECK),
            rust_i18n::t!("ai.mode_allow_all_desc").to_string(),
        ),
    ];

    let mut card = super::popups::popup_card_shell(p);
    for (idx, (mode, icon, desc)) in modes.into_iter().enumerate() {
        let active = mode == current;
        let pick = on_select.clone();
        let mut row = h_flex()
            .id(("ai-mode-opt", idx))
            .w_full()
            .px(rems(space::SM))
            .py(rems(space::XS))
            .gap(rems(space::SM))
            .justify_between()
            .items_center()
            .rounded(p.radius.sm)
            .cursor_pointer()
            .hover(|s| s.bg(p.surface.hover))
            .on_click(move |_, w, cx| pick(mode, w, cx));
        if active {
            row = row.bg(p.surface.selected);
        }
        row = row.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(rems(space::XS))
                .items_start()
                .child(
                    div()
                        .flex_shrink_0()
                        .pt(px(2.0))
                        .text_color(if active { p.primary } else { p.text.muted })
                        .child(AppIconElement::new(icon).small()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(rems(typography::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.foreground)
                                .child(mode.label()),
                        )
                        .child(
                            // 描述需可收缩换行，否则中文长句会撑宽卡片把选中勾挤出去。
                            div()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.text.muted)
                                .child(desc),
                        ),
                ),
        );
        if active {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .text_color(p.success)
                    .child(AppIconElement::new(AppIcon::Ui(UiIcon::GREEN_CHECKMARK)).small()),
            );
        }
        card = card.child(row);
    }
    card.into_any_element()
}
