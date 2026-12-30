//! 运行中待发送消息队列（Queued Messages）折叠卡片与待确认投递草稿展示。
//!
//! 设计原理（Why）：
//! - 队列项明确展示“等待上一轮结束”或“发送失败保留草稿”，并区分附件等待状态；
//! - 队列项支持调整优先级、立即发送、编辑与撤回；失败草稿不会自动重试，必须由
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
        .p(rems(space::XS))
        .gap(rems(space::XS))
        .rounded(p.radius.md)
        .bg(p.surface.floating)
        .border_1()
        .border_color(p.divider(p.border))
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
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.foreground)
                                .child(rust_i18n::t!("ai.queue_title").to_string()),
                        )
                        .child(
                            div()
                                .px(rems(space::COMPACT))
                                .py(rems(space::XXS))
                                .rounded_full()
                                .bg(p.secondary)
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.foreground)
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
        let len = queue.len();
        for (idx, item) in queue.iter().enumerate() {
            card = card.child(render_queue_row(item, idx, len, p, cx));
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
    total: usize,
    p: &Palette,
    cx: &mut Context<AiAssistantView>,
) -> AnyElement {
    let id_send = item.id.clone();
    let id_edit = item.id.clone();
    let id_del = item.id.clone();
    let id_up = item.id.clone();
    let id_down = item.id.clone();
    let waiting = item.is_waiting();
    let send_tip = if waiting {
        rust_i18n::t!("ai.queue_send_now").to_string()
    } else {
        rust_i18n::t!("ai.queue_retry").to_string()
    };
    let edit_tip = rust_i18n::t!("ai.queue_edit").to_string();
    let del_tip = rust_i18n::t!("ai.queue_delete").to_string();
    let up_tip = rust_i18n::t!("ai.queue_move_up").to_string();
    let down_tip = rust_i18n::t!("ai.queue_move_down").to_string();

    let mut status_row = h_flex().gap(rems(space::XS)).items_center().flex_wrap();
    match &item.status {
        QueueItemStatus::WaitingTurn => {
            status_row = status_row.child(
                div()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(rust_i18n::t!("ai.queue_item_waiting").to_string()),
            );
        }
        QueueItemStatus::SendFailed { reason } => {
            status_row = status_row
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
    }
    if !item.attachments.is_empty() {
        status_row = status_row.child(attachments_badge(item.attachments.len(), p));
    }

    let mut actions = h_flex()
        .flex_shrink_0()
        .gap(rems(space::XXS))
        .items_center();
    if waiting {
        actions = actions
            .child(
                Button::new(SharedString::from(format!("ai-q-up-{}", item.id)))
                    .ghost()
                    .xsmall()
                    .disabled(idx == 0)
                    .accessibility_label(up_tip.clone())
                    .tooltip(up_tip)
                    .child(
                        div()
                            .text_color(p.text.muted)
                            .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_UP)).small()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.move_queued_item(&id_up, true, cx);
                    })),
            )
            .child(
                Button::new(SharedString::from(format!("ai-q-down-{}", item.id)))
                    .ghost()
                    .xsmall()
                    .disabled(idx + 1 >= total)
                    .accessibility_label(down_tip.clone())
                    .tooltip(down_tip)
                    .child(
                        div()
                            .text_color(p.text.muted)
                            .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_DOWN)).small()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.move_queued_item(&id_down, false, cx);
                    })),
            );
    }
    actions = actions
        .child(
            Button::new(SharedString::from(format!("ai-q-send-{}", item.id)))
                .ghost()
                .xsmall()
                .accessibility_label(send_tip.clone())
                .tooltip(send_tip)
                .child(
                    div()
                        .text_color(p.text.muted)
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::CHEVRON_RIGHT)).small()),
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

    v_flex()
        .id(("ai-queued-row", idx))
        .w_full()
        .px(rems(space::COMPACT))
        .py(rems(space::XS))
        .gap(rems(space::XXS))
        .rounded(p.radius.sm)
        .hover(|s| s.bg(p.secondary))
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
                        .child(prompt_preview(item)),
                )
                .child(actions),
        )
        .child(status_row)
        .into_any_element()
}
