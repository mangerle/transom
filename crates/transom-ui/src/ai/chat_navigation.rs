//! AI 对话导航栏：分支切换、历史分页加载与会话内搜索面板。

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::*;
use transom_ai_contracts::SessionSearchHitKind;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use super::view::AiAssistantView;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

impl AiAssistantView {
    /// 渲染会话导航栏；仅在存在活动对话或搜索面板展开时展示。
    pub(super) fn render_chat_navigation_bar(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let has_conversation = self.state.conversation.active_conversation_id.is_some();
        if !has_conversation && !self.state.conversation.search_open {
            return None;
        }
        let mut row = h_flex()
            .w_full()
            .px(rems(space::SM))
            .py(rems(space::XS))
            .gap(rems(space::XS))
            .items_center()
            .justify_between();
        let mut left = h_flex()
            .flex_1()
            .min_w_0()
            .gap(rems(space::XS))
            .items_center()
            .overflow_hidden();
        if self.state.has_multiple_branches() {
            left = left.child(
                div()
                    .flex_shrink_0()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.branch_label").to_string()),
            );
            for (index, branch) in self.state.conversation.branches.iter().enumerate() {
                let view = cx.entity();
                let leaf_id = branch.leaf_entry_id.clone();
                let button = if branch.active {
                    Button::new(("ai-branch-chip", index))
                        .primary()
                        .xsmall()
                        .label(branch.label.clone())
                } else {
                    Button::new(("ai-branch-chip", index))
                        .ghost()
                        .xsmall()
                        .label(branch.label.clone())
                };
                left = left.child(button.on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        this.switch_conversation_branch(&leaf_id, cx);
                    });
                }));
            }
        }
        if self.state.conversation.history_has_more {
            let view = cx.entity();
            left = left.child(
                Button::new("ai-load-earlier-history")
                    .ghost()
                    .xsmall()
                    .label(rust_i18n::t!("ai.load_earlier_history").to_string())
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.load_earlier_history(cx));
                    }),
            );
        }
        row = row.child(left);
        let search_label = if self.state.conversation.search_open {
            rust_i18n::t!("ai.chat_search_close").to_string()
        } else {
            rust_i18n::t!("ai.chat_search_open").to_string()
        };
        let view = cx.entity();
        row = row.child(
            Button::new("ai-chat-search-toggle")
                .ghost()
                .xsmall()
                .accessibility_label(search_label.clone())
                .tooltip(search_label)
                .child(
                    AppIconElement::new(AppIcon::Ui(if self.state.conversation.search_open {
                        UiIcon::CLOSE
                    } else {
                        UiIcon::SEARCH
                    }))
                    .small(),
                )
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.toggle_chat_search(window, cx));
                }),
        );
        let mut container = v_flex()
            .w_full()
            .min_w_0()
            .border_b_1()
            .border_color(p.divider(p.border))
            .bg(p.background)
            .child(row);
        if self.state.conversation.search_open {
            container = container.child(self.render_search_panel(p, cx));
        }
        Some(container.into_any_element())
    }

    fn render_search_panel(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let query = self.chat_search_input.read(cx).value().trim().to_owned();
        let include_tools = self.state.conversation.search_include_tools;
        let view_include = cx.entity();
        let view_submit = cx.entity();
        let include_btn = if include_tools {
            Button::new("ai-search-include-tools")
                .primary()
                .xsmall()
                .label(rust_i18n::t!("ai.chat_search_tools").to_string())
        } else {
            Button::new("ai-search-include-tools")
                .ghost()
                .xsmall()
                .label(rust_i18n::t!("ai.chat_search_tools").to_string())
        };
        let mut panel = v_flex()
            .w_full()
            .px(rems(space::SM))
            .pb(rems(space::XS))
            .gap(rems(space::XS))
            .child(
                h_flex()
                    .w_full()
                    .gap(rems(space::XS))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.chat_search_input).small()),
                    )
                    .child(include_btn.on_click(move |_, _, cx| {
                        view_include.update(cx, |this, cx| this.toggle_search_include_tools(cx));
                    }))
                    .child(
                        Button::new("ai-search-submit")
                            .ghost()
                            .xsmall()
                            .label(rust_i18n::t!("ai.chat_search_submit").to_string())
                            .on_click(move |_, _, cx| {
                                view_submit.update(cx, |this, cx| this.run_conversation_search(cx));
                            }),
                    ),
            );
        if query.is_empty() {
            return panel.into_any_element();
        }
        let results = &self.state.conversation.search_results;
        if results.is_empty() {
            panel = panel.child(
                div()
                    .px(rems(space::XS))
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.chat_search_empty").to_string()),
            );
            return panel.into_any_element();
        }
        let mut list = v_flex()
            .w_full()
            .max_h(rems(12.0))
            .overflow_y_scrollbar()
            .gap(rems(space::XXS));
        for (index, hit) in results.iter().enumerate() {
            let view = cx.entity();
            let entry_id = hit.entry_id.clone();
            let kind_label = match hit.kind {
                SessionSearchHitKind::Assistant => {
                    rust_i18n::t!("ai.chat_search_kind_answer").to_string()
                }
                SessionSearchHitKind::Tool => rust_i18n::t!("ai.chat_search_kind_tool").to_string(),
            };
            list = list.child(
                h_flex()
                    .id(("ai-search-hit", index))
                    .w_full()
                    .gap(rems(space::XS))
                    .items_center()
                    .px(rems(space::XS))
                    .py(rems(space::XXS))
                    .rounded(p.radius.sm)
                    .cursor_pointer()
                    .hover(|style| style.bg(p.surface.hover))
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.jump_to_search_hit(&entry_id, cx);
                        });
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(rems(space::COMPACT))
                            .py(rems(space::XXS))
                            .rounded_full()
                            .bg(p.secondary)
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.text.muted)
                            .child(kind_label),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.foreground)
                            .child(hit.snippet.clone()),
                    ),
            );
        }
        panel.child(list).into_any_element()
    }
}
