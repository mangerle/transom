//! 对话流内的极简工具与 Shell 命令输出卡片渲染。

use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, DomainIcon, UiIcon};

use crate::app::ai::cards::{ChatItemCallbacks, ChatItemRenderParams};
use crate::app::ai::state::UiChatItem;
use crate::app::ai::tool_card_body::{
    render_compare_equal_banner, render_subagent_footer_actions, render_subagent_task_block,
    tool_row_icon,
};
use crate::theme::tokens::{space, typography};

/// 渲染对话流中的工具调用单行与可点击展开的 Shell / 详情框。
pub(in crate::app::ai) fn render_tool_card(
    params: &ChatItemRenderParams<'_>,
    callbacks: ChatItemCallbacks,
) -> AnyElement {
    let p = params.p;
    let UiChatItem::ToolCard {
        id,
        call_id,
        running,
        tool_name,
        host_label,
        risk_label,
        summary,
        output,
        ok,
        duration_ms,
        diff_preview,
        revert_target_path,
        revert_backup_path,
        ..
    } = params.item
    else {
        return div().into_any_element();
    };

    let is_cmd = matches!(
        tool_name.as_str(),
        "remote_exec" | "remote_exec_bulk" | "container_ops"
    );
    let on_toggle = callbacks.on_toggle_expand;
    let row_title = if summary.trim().is_empty() {
        format!("{tool_name} ({host_label})")
    } else {
        summary.clone()
    };
    let session_key = if call_id.is_empty() { id } else { call_id };
    let output_state = params.tool_outputs.session(session_key);
    output_state.prepare_auto_follow(*running);

    let mut header = h_flex()
        .id(SharedString::from(format!("ai-tool-{id}")))
        .w_full()
        .px(rems(space::XS))
        .py(px(3.0))
        .gap(px(6.0))
        .items_center()
        .justify_between()
        .rounded(p.radius.sm)
        .cursor_pointer()
        .hover(|s| s.bg(p.surface.hover))
        .on_click(move |_, window, cx| on_toggle(window, cx))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(6.0))
                .items_center()
                .overflow_hidden()
                .child(if *running {
                    div()
                        .flex_shrink_0()
                        .child(Spinner::new().small().color(p.primary))
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .text_color(if *ok { p.text.muted } else { p.danger })
                        .child(AppIconElement::new(tool_row_icon(tool_name)).small())
                        .into_any_element()
                })
                .child({
                    let mut title_el = div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(rems(typography::CAPTION))
                        .text_color(if params.expanded {
                            p.foreground
                        } else {
                            p.text.muted
                        });
                    if is_cmd {
                        title_el = title_el.font_family("monospace");
                    }
                    title_el.child(row_title)
                }),
        );

    let mut right = h_flex().flex_shrink_0().gap(px(6.0)).items_center();
    let trimmed_host = host_label.trim();
    if !trimmed_host.is_empty() && trimmed_host != rust_i18n::t!("ai.scope_global_label").as_ref() {
        right = right.child(
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(p.radius.sm)
                .bg(p.secondary)
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(trimmed_host.to_owned()),
        );
    }
    if *duration_ms > 0 {
        let dur_str = if *duration_ms >= 1000 {
            format!("{:.1}s", *duration_ms as f64 / 1000.0)
        } else {
            format!("{duration_ms}ms")
        };
        right = right.child(
            div()
                .font_family("monospace")
                .text_size(rems(typography::CAPTION))
                .text_color(p.text.muted)
                .child(dur_str),
        );
    }
    if *running {
        right = right.child(
            div()
                .px(px(5.0))
                .py(px(1.0))
                .rounded_full()
                .bg(p.tone.primary_subtle)
                .text_size(rems(typography::CAPTION))
                .text_color(p.primary)
                .child(rust_i18n::t!("ai.tool_running_badge").to_string()),
        );
    } else if !*ok {
        right = right.child(
            div()
                .text_color(p.danger)
                .child(AppIconElement::new(AppIcon::Ui(UiIcon::ERROR)).small()),
        );
    }
    right = right.child(
        div().text_color(p.text.muted).child(
            AppIconElement::new(AppIcon::Ui(if params.expanded {
                UiIcon::CHEVRON_DOWN
            } else {
                UiIcon::CHEVRON_RIGHT
            }))
            .small(),
        ),
    );
    header = header.child(right);

    let mut root = v_flex().w_full().gap(rems(space::XXS)).child(header);
    if tool_name == "remote_exec_bulk" {
        let rows = crate::app::ai::bulk_matrix::parse_bulk_matrix(output);
        if !rows.is_empty() {
            root = root.child(crate::app::ai::bulk_matrix::render_bulk_matrix(
                id,
                &rows,
                params.expanded,
                p,
            ));
            return root.into_any_element();
        }
    }
    if !params.expanded {
        if *running {
            let live_handle = output_state.scroll_handle();
            let live_state = output_state.clone();
            let mut live_box = v_flex()
                .id(SharedString::from(format!("ai-tool-live-{id}")))
                .w_full()
                .max_h(rems(7.5))
                .track_scroll(&live_handle)
                .overflow_y_scrollbar()
                .on_scroll(move |event, _, cx| {
                    cx.stop_propagation();
                    live_state.on_scroll(event);
                })
                .px(rems(space::SM))
                .py(rems(space::XS))
                .gap(px(2.0))
                .rounded(p.radius.md)
                .bg(p.secondary)
                .border_1()
                .border_color(p.primary.opacity(0.3))
                .font_family("monospace")
                .text_size(rems(typography::CAPTION));
            if is_cmd && !summary.trim().is_empty() {
                live_box =
                    live_box.child(div().text_color(p.text.muted).child(format!("$ {summary}")));
            }
            let live_output = if tool_name == "delegate_task"
                && output.trim().is_empty()
                && let Some(sub) = params.subagent_task
            {
                let tail: Vec<&str> = sub.log.lines().rev().take(4).collect();
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            } else {
                output.clone()
            };
            if live_output.trim().is_empty() {
                live_box = live_box.child(
                    h_flex()
                        .gap(px(5.0))
                        .items_center()
                        .child(Spinner::new().xsmall().color(p.primary))
                        .child(
                            div()
                                .text_color(p.text.muted)
                                .child(rust_i18n::t!("ai.tool_waiting_output").to_string()),
                        ),
                );
            } else {
                live_box = live_box.child(div().text_color(p.foreground).child(live_output));
            }
            root = root.child(live_box);
        }
        return root.into_any_element();
    }

    let box_title = if is_cmd {
        rust_i18n::t!("ai.tool_shell_header", host = host_label).to_string()
    } else {
        format!("{tool_name} · {host_label}")
    };
    let mut actions = h_flex().gap(px(4.0)).items_center();
    if !output.trim().is_empty() {
        let out_key = format!("tool-out-{id}");
        let is_copied = params.copied_key == Some(out_key.as_str());
        let on_copy = Rc::clone(&callbacks.code.on_copy);
        let out_text = output.clone();
        let copy_tip = if is_copied {
            rust_i18n::t!("ai.copied").to_string()
        } else {
            rust_i18n::t!("ai.copy_output").to_string()
        };
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-copy-out-{id}")))
                .ghost()
                .xsmall()
                .accessibility_label(copy_tip.clone())
                .tooltip(copy_tip)
                .child(
                    AppIconElement::new(AppIcon::Ui(if is_copied {
                        UiIcon::CHECK
                    } else {
                        UiIcon::COPY
                    }))
                    .small(),
                )
                .on_click(move |_, w, cx| on_copy(out_key.clone(), out_text.clone(), w, cx)),
        );
    }
    if matches!(tool_name.as_str(), "remote_exec" | "remote_exec_bulk")
        && !summary.trim().is_empty()
    {
        let cmd_name = summary.chars().take(32).collect::<String>();
        let cmd_text = summary.clone();
        let on_snip = Rc::clone(&callbacks.code.on_save_snippet);
        actions = actions.child(
            Button::new(SharedString::from(format!("ai-save-snip-{id}")))
                .ghost()
                .xsmall()
                .label(rust_i18n::t!("ai.save_as_snippet").to_string())
                .on_click(move |_, w, cx| on_snip(cmd_name.clone(), cmd_text.clone(), w, cx)),
        );
    }

    let out_handle = output_state.scroll_handle();
    let out_state = output_state.clone();
    let mut body = v_flex()
        .id(SharedString::from(format!("ai-tool-out-{id}")))
        .w_full()
        .min_h_0()
        .max_h(rems(18.0))
        .track_scroll(&out_handle)
        .overflow_y_scrollbar()
        .on_scroll(move |event, _, cx| {
            cx.stop_propagation();
            out_state.on_scroll(event);
        })
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(px(4.0))
        .font_family("monospace")
        .text_size(rems(typography::CAPTION));
    if is_cmd && !summary.trim().is_empty() {
        body = body.child(div().text_color(p.text.muted).child(format!("$ {summary}")));
    }
    if tool_name == "delegate_task"
        && let Some(sub_el) =
            render_subagent_task_block(params, callbacks.on_toggle_full_output.clone(), p)
    {
        body = body.child(sub_el);
    }
    if let Some(diff) = diff_preview {
        body = body.child(crate::app::ai::diff_view::render_diff_block(diff, p));
    } else if tool_name == "compare_hosts" && *ok {
        body = body.child(render_compare_equal_banner(p));
    }
    if !output.trim().is_empty() {
        let on_full = callbacks.on_toggle_full_output;
        body = body.child(crate::app::ai::diff_view::render_log_output(
            id,
            output,
            params.full_output_expanded,
            p,
            move |w, cx| on_full(w, cx),
        ));
    }

    let status_icon = if *ok { UiIcon::CHECK } else { UiIcon::CLOSE };
    let status_color = if *ok { p.success } else { p.danger };
    let mut parts = vec![if *ok {
        rust_i18n::t!("ai.status_ok").to_string()
    } else {
        rust_i18n::t!("ai.status_fail").to_string()
    }];
    if !risk_label.trim().is_empty() {
        parts.push(risk_label.clone());
    }
    if *duration_ms > 0 {
        parts.push(format!("{duration_ms}ms"));
    }
    let status_label = parts.join(" · ");

    let shell_box = v_flex()
        .w_full()
        .rounded(p.radius.md)
        .bg(p.surface.ghost)
        .border_1()
        .border_color(if *ok {
            p.stroke.faint
        } else {
            p.danger.opacity(0.35)
        })
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px(rems(space::SM))
                .py(px(4.5))
                .bg(p.surface.faint)
                .justify_between()
                .items_center()
                .border_b_1()
                .border_color(p.stroke.faint)
                .child(
                    div()
                        .font_family(p.mono_font_family.clone())
                        .text_size(rems(typography::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text.subtle)
                        .child(box_title),
                )
                .child(actions),
        )
        .child(
            div()
                .w_full()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(body),
        )
        .child({
            let mut footer = h_flex()
                .w_full()
                .px(rems(space::SM))
                .py(px(4.0))
                .justify_between()
                .items_center()
                .gap(px(6.0));
            let mut left_actions = h_flex().items_center().gap(px(6.0));
            if *ok
                && let (Some(target_path), Some(backup_path)) =
                    (revert_target_path.as_ref(), revert_backup_path.as_ref())
            {
                let h_label = host_label.clone();
                let t_path = target_path.clone();
                let b_path = backup_path.clone();
                let on_rev = callbacks.code.on_revert_remote_file.clone();
                left_actions = left_actions.child(
                    h_flex()
                        .id(SharedString::from(format!("ai-tool-revert-{id}")))
                        .px(px(6.0))
                        .py(px(2.0))
                        .gap(px(4.0))
                        .items_center()
                        .rounded(p.radius.sm)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.surface.floating)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.surface.hover))
                        .on_click(move |_, w, cx| {
                            on_rev(h_label.clone(), t_path.clone(), b_path.clone(), w, cx);
                        })
                        .child(
                            div()
                                .text_color(p.text.muted)
                                .child(AppIconElement::new(AppIcon::Ui(UiIcon::REFRESH)).small()),
                        )
                        .child(
                            div()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.foreground)
                                .child(rust_i18n::t!("ai.tool_revert_remote").to_string()),
                        ),
                );
            }
            if !host_label.trim().is_empty()
                && host_label.as_str() != rust_i18n::t!("ai.scope_global_label").as_ref()
                && host_label.as_str() != rust_i18n::t!("ai.scope_local_label").as_ref()
                && !host_label.contains('↔')
            {
                let jump_host = host_label.clone();
                let on_jump = callbacks.code.on_jump_to_terminal.clone();
                left_actions = left_actions.child(
                    h_flex()
                        .id(SharedString::from(format!("ai-tool-jump-{id}")))
                        .px(px(6.0))
                        .py(px(2.0))
                        .gap(px(4.0))
                        .items_center()
                        .rounded(p.radius.sm)
                        .border_1()
                        .border_color(p.border)
                        .bg(p.surface.floating)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.surface.hover))
                        .on_click(move |_, w, cx| {
                            on_jump(jump_host.clone(), w, cx);
                        })
                        .child(div().text_color(p.text.muted).child(
                            AppIconElement::new(AppIcon::Domain(DomainIcon::TERMINAL)).small(),
                        ))
                        .child(
                            div()
                                .text_size(rems(typography::CAPTION))
                                .text_color(p.foreground)
                                .child(rust_i18n::t!("ai.tool_jump_terminal").to_string()),
                        ),
                );
            }
            if tool_name == "delegate_task"
                && let Some(sub) = params.subagent_task
                && sub.dto.status == transom_core::AiManagedTaskStatus::Running
            {
                let (followup_btn, stop_btn) = render_subagent_footer_actions(
                    id,
                    &sub.dto.task_id,
                    p,
                    callbacks.code.on_subagent_action.clone(),
                );
                left_actions = left_actions.child(followup_btn).child(stop_btn);
            }
            footer = footer.child(left_actions);
            footer.child(
                h_flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_color(status_color)
                            .child(AppIconElement::new(AppIcon::Ui(status_icon)).small()),
                    )
                    .child(
                        div()
                            .text_size(rems(typography::CAPTION))
                            .text_color(status_color)
                            .child(status_label),
                    ),
            )
        });
    root.child(shell_box).into_any_element()
}
