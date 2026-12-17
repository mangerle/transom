//! 长代码块与超大工具输出共用的分页底栏组件。

use std::rc::Rc;

use gpui_kit::base::{Disableable as _, h_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::app::ai::output_pages::PageWindow;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 分页底栏点击回调（参数为页下标）。
pub(in crate::app::ai) type PagerPageCallback = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// 渲染上一页/下一页与当前页行号范围的底栏。
pub(in crate::app::ai) fn render_output_pager(
    id: &str,
    window: &PageWindow,
    p: &Palette,
    on_page: PagerPageCallback,
) -> AnyElement {
    let prev_tip = rust_i18n::t!("ai.page_prev").to_string();
    let next_tip = rust_i18n::t!("ai.page_next").to_string();
    let summary = rust_i18n::t!(
        "ai.page_summary",
        page = window.page.saturating_add(1),
        total_pages = window.page_count,
        start = window.start_line.saturating_add(1),
        end = window.end_line,
        total = window.total_lines
    )
    .to_string();

    let prev_enabled = window.has_prev();
    let prev_page = window.page.saturating_sub(1);
    let prev_cb = on_page.clone();
    let next_enabled = window.has_next();
    let next_page = window.page.saturating_add(1);
    let next_cb = on_page;

    h_flex()
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .justify_between()
        .items_center()
        .gap(rems(space::COMPACT))
        .bg(p.surface.faint)
        .border_t_1()
        .border_color(p.stroke.faint)
        .child(
            Button::new(SharedString::from(format!("{id}-prev")))
                .ghost()
                .xsmall()
                .disabled(!prev_enabled)
                .accessibility_label(prev_tip.clone())
                .tooltip(prev_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_LEFT)).small()),
                )
                .on_click(move |_, w, cx| {
                    if prev_enabled {
                        prev_cb(prev_page, w, cx);
                    }
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_center()
                .truncate()
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(summary),
        )
        .child(
            Button::new(SharedString::from(format!("{id}-next")))
                .ghost()
                .xsmall()
                .disabled(!next_enabled)
                .accessibility_label(next_tip.clone())
                .tooltip(next_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_RIGHT)).small()),
                )
                .on_click(move |_, w, cx| {
                    if next_enabled {
                        next_cb(next_page, w, cx);
                    }
                }),
        )
        .into_any_element()
}
