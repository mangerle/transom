//! AI 面板运行中对话快捷胶囊切换栏：存在后台运行或多对话并发时展示，支持一键直达切换。

use gpui_kit::base::h_flex;
use gpui_kit::*;

use super::view::AiAssistantView;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

impl AiAssistantView {
    /// 存在后台运行中对话或多对话并发时，在消息流顶部渲染快捷胶囊切换栏。
    pub(super) fn render_running_tabs_bar(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active_conv = self.state.conversation.active_conversation_id.as_deref();
        let has_bg_run = self
            .state
            .run
            .active_runs
            .iter()
            .any(|run| run.conversation_id.as_deref() != active_conv || run.detached);
        if !has_bg_run && self.state.run.active_runs.len() < 2 {
            return None;
        }

        let mut bar = h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(6.0))
            .px(rems(space::SM))
            .py(px(6.0))
            .bg(p.surface.subtle)
            .border_b_1()
            .border_color(p.divider(p.border));

        for (idx, run) in self.state.run.active_runs.iter().enumerate() {
            let Some(cid) = run.conversation_id.as_deref() else {
                continue;
            };
            let is_current = active_conv == Some(cid) && !run.detached;
            let needs_approval = self.state.run.pending_approvals.iter().any(|approval| {
                approval.owner_run_id == run.run_id || approval.run_id == run.run_id
            });
            let title = self
                .state
                .conversation
                .conversations
                .iter()
                .find(|c| c.id == cid)
                .map(|c| c.title.trim())
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| rust_i18n::t!("ai.new_chat").to_string());
            let dot_color = if needs_approval { p.warning } else { p.success };
            let target_cid = cid.to_owned();
            let v_jump = cx.entity();

            let mut chip = h_flex()
                .id(("ai-running-tab", idx))
                .px(px(8.0))
                .py(px(3.0))
                .gap(px(5.0))
                .items_center()
                .rounded(p.radius.md)
                .border_1()
                .cursor_pointer()
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(dot_color),
                )
                .child(
                    div()
                        .max_w(px(140.0))
                        .truncate()
                        .text_size(rems(typography::CAPTION))
                        .child(title),
                )
                .on_click(move |_, _, cx| {
                    v_jump.update(cx, |this, cx| this.select_conversation(&target_cid, cx));
                });

            chip = if is_current {
                chip.bg(p.surface.selected)
                    .border_color(p.primary.opacity(0.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.foreground)
            } else {
                chip.bg(p.surface.floating)
                    .border_color(p.divider(p.border))
                    .text_color(p.text.muted)
                    .hover(|s| s.bg(p.surface.hover).text_color(p.foreground))
            };
            bar = bar.child(chip);
        }

        Some(bar.into_any_element())
    }
}
