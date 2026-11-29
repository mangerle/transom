//! 标签栏渲染模块入口。

mod badges;
mod item;
mod item_parts;
pub(super) use item_parts::render_tab_close_button;
pub(crate) mod menu;

use crate::app::AppShell;
use crate::divider::{DividerEdge, DividerStyled};
use crate::palette::Palette;
use crate::theme::tokens::{control, size};
use crate::widgets::{IconButton, IconButtonSize};
use gpui_kit::base::{Tabs, h_flex};
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::*;
use transom_ui_icons::AppIcon;
use transom_ui_icons::UiIcon;

impl AppShell {
    /// 渲染主工作区顶部标签栏。
    pub(super) fn render_tab_strip(
        &mut self,
        _window: &mut Window,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // 底边不画在容器上：活动标签的强调线要顶替自己那一段底边，容器级
        // 边框无法被条目内元素覆盖，改为条目与右侧空白区各自画一段。
        let mut tab_list = Tabs::new("workspace-tab-list")
            .h_full()
            .flex_none()
            .flex()
            .items_center();
        let app_entity = cx.entity().clone();
        // 并排菜单在每个标签上都显示：条目不足两个时置灰，避免用户以为功能
        // 不存在；右键标签时由 `tile_tab` 取标签栏左边那一条作搭档，左边是
        // 并排合并条目则整组加入，不会把网格里的成员拆出来。
        let entries = self.state.strip_entries();
        let can_tile = entries.len() >= 2;
        let tab_count = entries.len();

        for (index, entry) in entries.iter().enumerate() {
            if let Some(element) = item::render_tab_entry(item::TabEntryRenderParams {
                model: item::TabEntryModelParams {
                    shell: self,
                    entry,
                    can_tile,
                    palette: p,
                    app: &app_entity,
                },
                position: index + 1,
                size: tab_count,
                cx,
            }) {
                tab_list = tab_list.child(element);
            }
        }

        h_flex()
            .h(rems(size::TAB_BAR_HEIGHT))
            .flex_none()
            .items_center()
            .bg(p.tab_bar)
            .overflow_hidden()
            .child(tab_list)
            .child(
                div()
                    .h_full()
                    .flex_1()
                    .px_1p5()
                    .flex()
                    .items_center()
                    .border_color(p.divider(p.border))
                    .divider_edge(DividerEdge::Bottom, p.divider_width)
                    .child({
                        let menu_app = cx.entity().clone();
                        let shells = (*self.state.session.local_shells).clone();
                        let new_btn = IconButton::new(
                            "tab-strip-quick-new",
                            AppIcon::Ui(UiIcon::ADD),
                            rust_i18n::t!("app.new_local").to_string(),
                        )
                        .size(IconButtonSize::Compact)
                        .render()
                        .on_click(cx.listener(|this, _, window, cx| {
                            crate::connection::open_local_terminal(&mut this.state, window, cx);
                        }));
                        let menu_btn = Button::new("tab-strip-quick-new-shells")
                            .ghost()
                            .xsmall()
                            .compact()
                            .h(rems(control::COMPACT_ICON_BUTTON))
                            .dropdown_caret(true)
                            .accessibility_label(
                                rust_i18n::t!("app.local_shell_choose").to_string(),
                            )
                            .dropdown_menu_with_anchor(
                                Anchor::TopRight,
                                move |menu, window, cx| {
                                    crate::connection::build_local_terminal_menu(
                                        menu,
                                        &menu_app,
                                        shells.clone(),
                                        window,
                                        cx,
                                    )
                                },
                            );
                        // 两个按钮共用一块悬浮底色：新增与选择 Shell 原本是
                        // `DropdownButton` 的一体两半，悬停时整块变灰。底色只能挂在
                        // 共同容器上——`Button` 的 variant 自带 hover 样式，再对按钮
                        // 本身调用样式版 hover 会在同一条链设置两次，触发 GPUI 的
                        // "hover style already set" 断言（启动即 panic）；分别包裹
                        // 每个按钮则会让一块底色裂成互不相连的两块。
                        h_flex()
                            .items_center()
                            .rounded(p.radius.sm)
                            .hover(|s| s.bg(p.list_hover))
                            .child(new_btn)
                            .child(menu_btn)
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }
}
