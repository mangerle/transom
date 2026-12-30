//! AI 助手回复正文卡片与时间戳格式测试。

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use super::{ChatItemCallbacks, ChatItemRenderParams, copy_icon_and_tip};
use crate::app::ai::activity::activity_indicator;
use crate::app::ai::markdown_blocks::{
    MarkdownRenderParams, MarkdownSegment, render_markdown_content,
};
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 助手文本消息渲染参数。
pub(super) struct AssistantMessageParams<'a> {
    pub(super) id: &'a str,
    pub(super) text: &'a str,
    pub(super) cached_segments: Option<&'a [MarkdownSegment]>,
    pub(super) model: Option<&'a str>,
    pub(super) tokens_per_sec: Option<f32>,
    pub(super) streaming: bool,
    pub(super) show_streaming_hint: bool,
    pub(super) show_model_meta: bool,
    pub(super) reduce_motion: bool,
}

pub(super) fn render_assistant_message(
    msg: AssistantMessageParams<'_>,
    params: &ChatItemRenderParams<'_>,
    callbacks: &ChatItemCallbacks,
) -> AnyElement {
    let AssistantMessageParams {
        id,
        text,
        cached_segments,
        model,
        tokens_per_sec,
        streaming,
        show_streaming_hint,
        show_model_meta,
        reduce_motion,
    } = msg;
    let p = params.p;
    let content = render_markdown_content(MarkdownRenderParams {
        msg_id: id,
        text,
        cached_segments,
        copied_key: params.copied_key,
        has_active_terminal: params.has_active_terminal,
        p,
        callbacks: &callbacks.code,
    });
    if streaming {
        return render_streaming_assistant_shell(content, show_streaming_hint, reduce_motion, p);
    }
    let mut col = v_flex()
        .w_full()
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .child(content);
    // 仅在最终回复（`show_model_meta == true`）展示模型元数据与操作栏，避免中间播报被按钮打断。
    if show_model_meta {
        let mut meta_bar = h_flex().gap(rems(space::SM)).items_center();
        if let Some(m) = model {
            meta_bar = meta_bar.child(
                div()
                    .px(rems(space::COMPACT))
                    .py(rems(space::XXS))
                    .rounded(p.radius.sm)
                    .bg(p.surface.faint)
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(m.to_owned()),
            );
        }
        if let Some(tps) = tokens_per_sec {
            meta_bar = meta_bar.child(
                div()
                    .font_family(p.mono_font_family.clone())
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.disabled)
                    .child(format!("{tps:.1} tok/s")),
            );
        }
        let copy_key = format!("asst-{id}");
        let is_copied = params.copied_key == Some(copy_key.as_str());
        let (copy_icon, copy_tip) = copy_icon_and_tip(is_copied);
        let on_copy = Rc::clone(&callbacks.code.on_copy);
        let full_text = text.to_owned();
        let can_act = !id.starts_with("stream-") && !id.starts_with("local-u-");
        let regen_tip = rust_i18n::t!("ai.regenerate_reply").to_string();
        let fork_tip = rust_i18n::t!("ai.fork_conversation").to_string();
        let on_regen = Rc::clone(&callbacks.on_regenerate);
        let on_fork = Rc::clone(&callbacks.on_fork);
        let regen_id = id.to_owned();
        let fork_id = id.to_owned();
        let mut actions = h_flex().gap(rems(space::XS)).items_center();
        if can_act {
            actions = actions
                .child(
                    Button::new(SharedString::from(format!("ai-regen-asst-{id}")))
                        .ghost()
                        .xsmall()
                        .accessibility_label(regen_tip.clone())
                        .tooltip(regen_tip)
                        .child(
                            div()
                                .text_color(p.text.muted)
                                .child(AppIconElement::new(AppIcon::Ui(UiIcon::REFRESH)).small()),
                        )
                        .on_click(move |_, w, cx| on_regen(regen_id.clone(), w, cx)),
                )
                .child(
                    Button::new(SharedString::from(format!("ai-fork-asst-{id}")))
                        .ghost()
                        .xsmall()
                        .accessibility_label(fork_tip.clone())
                        .tooltip(fork_tip)
                        .child(
                            div()
                                .text_color(p.text.muted)
                                .child(AppIconElement::new(AppIcon::Ui(UiIcon::MERGE)).small()),
                        )
                        .on_click(move |_, w, cx| on_fork(fork_id.clone(), w, cx)),
                );
        }
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-copy-asst-{id}")))
                .ghost()
                .xsmall()
                .accessibility_label(copy_tip.clone())
                .tooltip(copy_tip)
                .child(
                    div()
                        .text_color(if is_copied { p.success } else { p.text.muted })
                        .child(AppIconElement::new(AppIcon::Ui(copy_icon)).small()),
                )
                .on_click(move |_, w, cx| {
                    on_copy(copy_key.clone(), full_text.clone(), w, cx);
                }),
        );

        col = col.child(
            h_flex()
                .w_full()
                .pt(rems(space::XXS))
                .justify_between()
                .items_center()
                .child(meta_bar)
                .child(actions),
        );
    }
    col.into_any_element()
}

/// 用独立内容子视图装配流式助手回复外壳与生成中提示。
pub(in crate::app::ai) fn render_streaming_assistant_shell(
    content: AnyElement,
    show_hint: bool,
    reduce_motion: bool,
    p: &Palette,
) -> AnyElement {
    let mut col = v_flex()
        .w_full()
        .py(rems(space::XS))
        .gap(rems(space::XS))
        .child(content);
    if show_hint {
        col = col.child(
            h_flex()
                .pt(rems(space::XS))
                .gap(rems(space::COMPACT))
                .items_center()
                .child(
                    div()
                        .w(rems(space::MD))
                        .h(rems(space::MD))
                        .rounded_full()
                        .bg(p.tone.primary_subtle)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(activity_indicator(reduce_motion, true, p.primary)),
                )
                .child(
                    div()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.text.muted)
                        .child(rust_i18n::t!("ai.streaming_code").to_string()),
                ),
        );
    }
    col.into_any_element()
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};

    use super::super::format_relative_timestamp;

    #[test]
    fn formats_relative_timestamps_across_ranges() {
        let now = Utc.with_ymd_and_hms(2026, 11, 27, 10, 0, 0).unwrap();

        assert_eq!(
            format_relative_timestamp(Utc.with_ymd_and_hms(2026, 11, 27, 9, 59, 30).unwrap(), now),
            rust_i18n::t!("ai.time_just_now").as_ref()
        );
        assert_eq!(
            format_relative_timestamp(Utc.with_ymd_and_hms(2026, 11, 27, 9, 45, 0).unwrap(), now),
            rust_i18n::t!("ai.time_mins_ago", count = 15).as_ref()
        );
        assert_eq!(
            format_relative_timestamp(Utc.with_ymd_and_hms(2026, 11, 27, 7, 0, 0).unwrap(), now),
            rust_i18n::t!("ai.time_hours_ago", count = 3).as_ref()
        );
        let older =
            format_relative_timestamp(Utc.with_ymd_and_hms(2026, 11, 25, 8, 30, 0).unwrap(), now);
        assert!(!older.is_empty() && older.contains(':'));
    }
}
