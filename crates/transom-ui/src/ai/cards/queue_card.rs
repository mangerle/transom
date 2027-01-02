//! 运行中排队消息队列（Queued Messages）折叠卡片与待确认投递草稿展示。
//!
//! 设计原理（Why）：
//! - 卡片视觉与下方输入框保持一致（同圆角、同背景与轻阴影），正常排队项仅单行展示
//!   消息正文与“立即发送 / 编辑 / 删除”三个高频操作，避免重复状态副行拉高空间；
//! - 仅在发送失败（保留草稿）或含附件时展示次级状态行；失败草稿不会自动重试，必须由
//!   用户明确执行重试或撤回；
//! - 提交后超过确认时限仍未收到节点启动事件的投递展示为“投递待确认”，仅提供
//!   核对投递入口，避免对可能有副作用的请求静默重发。

use gpui_kit::base::{Disableable as _, h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use crate::app::ai::chat_column;
use crate::app::ai::queue::{PendingPromptDelivery, QueueItemStatus, QueuedPrompt};
use crate::app::ai::view::AiAssistantView;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 渲染输入框正上方的 Queued Messages 折叠队列卡片与未知投递草稿。
pub(in crate::app::ai) fn render_queued_messages_card(
    view: &AiAssistantView,
    p: &Palette,
    cx: &mut Context<AiAssistantView>,
) -> Option<AnyElement> {
    let queue = &view.state.run.queued_messages;
    let pending_delivery = view
        .state
        .current_run()
        .and_then(|run| run.pending_delivery.as_ref())
        .filter(|delivery| delivery.ack_timed_out);
    if queue.is_empty() && pending_delivery.is_none() {
        return None;
    }
    let count = queue
        .len()
        .saturating_add(usize::from(pending_delivery.is_some()));
    let expanded = view.state.run.queue_expanded;
    let chevron = if expanded {
        UiIcon::CHEVRON_DOWN
    } else {
        UiIcon::CHEVRON_RIGHT
    };
    let status_note = if view.state.run.queue_paused_by_cancel {
        rust_i18n::t!("ai.queue_paused_hint").to_string()
    } else if pending_delivery.is_some() && queue.is_empty() {
        rust_i18n::t!("ai.queue_delivery_unknown_hint").to_string()
    } else {
        rust_i18n::t!("ai.queue_status_queued").to_string()
    };

    let mut card = v_flex()
        .w_full()
        .px(rems(space::SM))
        .py(rems(space::SM))
        .gap(rems(space::XS))
        .rounded(p.radius.lg)
        .bg(p.background)
        .border_1()
        .border_color(p.divider(p.border))
        .shadow_sm()
        .child(
            h_flex()
                .id("ai-queue-header")
                .w_full()
                .px(rems(space::XS))
                .justify_between()
                .items_center()
                .gap(rems(space::COMPACT))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.run.queue_expanded = !this.state.run.queue_expanded;
                    cx.notify();
                }))
                .child(
                    h_flex()
                        .flex_1()
                        .gap(rems(space::COMPACT))
                        .items_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_size(rems(typography::CAPTION))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text.muted)
                                .child(rust_i18n::t!("ai.queue_title").to_string()),
                        )
                        .child(
                            h_flex()
                                .min_w(rems(1.125))
                                .h(rems(1.125))
                                .px(rems(space::XS))
                                .rounded_full()
                                .bg(p.secondary)
                                .items_center()
                                .justify_center()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.text.muted)
                                .child(count.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.text.muted)
                                .child(status_note),
                        ),
                )
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(chevron)).small()),
                ),
        );

    if let Some(delivery) = pending_delivery {
        let run_id = view
            .state
            .current_run()
            .map(|run| run.run_id.clone())
            .unwrap_or_default();
        card = card.child(render_pending_delivery_row(delivery, &run_id, p, cx));
    }
    if expanded {
        for (idx, item) in queue.iter().enumerate() {
            card = card.child(render_queue_row(item, idx, p, cx));
        }
    }

    Some(
        div()
            .w_full()
            .px(rems(space::SM))
            .pb(rems(space::XS))
            .child(chat_column(card))
            .into_any_element(),
    )
}

fn prompt_preview(item: &QueuedPrompt) -> String {
    let preview = item.prompt.lines().next().unwrap_or("").trim().to_owned();
    if preview.is_empty() && !item.attachments.is_empty() {
        rust_i18n::t!("ai.queue_attachments_only", count = item.attachments.len()).to_string()
    } else {
        preview
    }
}

fn attachments_badge(count: usize, p: &Palette) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .gap(rems(space::XXS))
        .items_center()
        .child(
            div()
                .text_color(p.text.muted)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::LIST_FILES)).small()),
        )
        .child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(rust_i18n::t!("ai.queue_attachments_only", count = count).to_string()),
        )
        .into_any_element()
}

fn render_pending_delivery_row(
    delivery: &PendingPromptDelivery,
    run_id: &str,
    p: &Palette,
    cx: &mut Context<AiAssistantView>,
) -> AnyElement {
    let preview = prompt_preview(&delivery.draft);
    let probing = delivery.probe_request_id.is_some();
    let status_text = if probing {
        rust_i18n::t!("ai.queue_delivery_probing").to_string()
    } else if delivery.last_probe_active == Some(false) {
        rust_i18n::t!("ai.queue_probe_not_active").to_string()
    } else {
        rust_i18n::t!("ai.queue_delivery_pending").to_string()
    };
    let probe_tip = rust_i18n::t!("ai.queue_probe_delivery").to_string();
    let run_id = run_id.to_owned();
    let mut status_row = h_flex()
        .gap(rems(space::XS))
        .items_center()
        .child(
            div()
                .text_color(p.warning)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::WARNING)).small()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(rems(typography::CAPTION))
                .text_color(p.warning)
                .child(status_text),
        );
    if !delivery.draft.attachments.is_empty() {
        status_row = status_row.child(attachments_badge(delivery.draft.attachments.len(), p));
    }
    let mut actions = h_flex()
        .flex_shrink_0()
        .gap(rems(space::XXS))
        .items_center();
    actions = actions.child(
        Button::new(SharedString::from(format!("ai-q-probe-{run_id}")))
            .ghost()
            .xsmall()
            .disabled(probing)
            .accessibility_label(probe_tip.clone())
            .tooltip(probe_tip)
            .child(AppIconElement::new(AppIcon::Ui(UiIcon::REFRESH)).small())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.probe_pending_delivery(&run_id, cx);
            })),
    );
    v_flex()
        .w_full()
        .px(rems(space::COMPACT))
        .py(rems(space::XS))
        .gap(rems(space::XXS))
        .rounded(p.radius.sm)
        .bg(p.warning.opacity(0.08))
        .border_1()
        .border_color(p.warning.opacity(0.35))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap(rems(space::COMPACT))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(rems(typography::CAPTION))
                        .text_color(p.foreground)
                        .child(preview),
                )
                .child(actions),
        )
        .child(status_row)
        .into_any_element()
}

fn render_queue_row(
    item: &QueuedPrompt,
    idx: usize,
    p: &Palette,
    cx: &mut Context<AiAssistantView>,
) -> AnyElement {
    let id_send = item.id.clone();
    let id_edit = item.id.clone();
    let id_del = item.id.clone();
    let send_tip = if item.is_waiting() {
        rust_i18n::t!("ai.queue_send_now").to_string()
    } else {
        rust_i18n::t!("ai.queue_retry").to_string()
    };
    let edit_tip = rust_i18n::t!("ai.queue_edit").to_string();
    let del_tip = rust_i18n::t!("ai.queue_delete").to_string();

    let status_row = build_queue_status_row(item, p);

    let actions = h_flex()
        .flex_shrink_0()
        .gap(rems(space::XXS))
        .items_center()
        .child(
            Button::new(SharedString::from(format!("ai-q-send-{}", item.id)))
                .ghost()
                .xsmall()
                .accessibility_label(send_tip.clone())
                .tooltip(send_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::ARROW_RIGHT)).small()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.send_queued_now(&id_send, cx);
                })),
        )
        .child(
            Button::new(SharedString::from(format!("ai-q-edit-{}", item.id)))
                .ghost()
                .xsmall()
                .accessibility_label(edit_tip.clone())
                .tooltip(edit_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::EDIT)).small()),
                )
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.edit_queued_item(&id_edit, w, cx);
                })),
        )
        .child(
            Button::new(SharedString::from(format!("ai-q-del-{}", item.id)))
                .ghost()
                .xsmall()
                .accessibility_label(del_tip.clone())
                .tooltip(del_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::DELETE)).small()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.remove_queued_item(&id_del, cx);
                })),
        );

    let mut row = v_flex()
        .id(("ai-queued-row", idx))
        .w_full()
        .px(rems(space::XS))
        .py(rems(space::XS))
        .gap(rems(space::XXS))
        .rounded(p.radius.sm)
        .hover(|s| s.bg(p.secondary))
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .items_center()
                .gap(rems(space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(rems(typography::BODY))
                        .text_color(p.foreground)
                        .child(prompt_preview(item)),
                )
                .child(actions),
        );

    if let Some(status) = status_row {
        row = row.child(status);
    }

    row.into_any_element()
}

/// 仅在发送失败或携带附件时构建次级状态行，正常等待项保持单行紧凑展示。
fn build_queue_status_row(item: &QueuedPrompt, p: &Palette) -> Option<AnyElement> {
    let is_failed = matches!(item.status, QueueItemStatus::SendFailed { .. });
    if !is_failed && item.attachments.is_empty() {
        return None;
    }
    let mut row = h_flex().gap(rems(space::XS)).items_center().flex_wrap();
    if let QueueItemStatus::SendFailed { reason } = &item.status {
        row = row
            .child(
                h_flex()
                    .gap(rems(space::XXS))
                    .items_center()
                    .child(
                        div()
                            .text_color(p.danger)
                            .child(AppIconElement::new(AppIcon::Ui(UiIcon::ERROR)).small()),
                    )
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(p.danger)
                            .child(rust_i18n::t!("ai.queue_item_failed").to_string()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(reason.clone()),
            );
    }
    if !item.attachments.is_empty() {
        row = row.child(attachments_badge(item.attachments.len(), p));
    }
    Some(row.into_any_element())
}
