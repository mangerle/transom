//! AI 消息流辅助渲染组件：运行态焦点行与错误提示横幅。

use std::collections::HashSet;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::*;
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use super::cards::{ChatItemCallbacks, ChatItemRenderParams, render_chat_item};
use super::markdown_blocks::CodeBlockCallbacks;
use super::message_stream::MessageStreamView;
use super::plan_card::render_scroll_bottom_button;
use super::state::UiChatItem;
use super::task_bar::UiManagedTask;
use super::turn_nav::{TurnNavEntry, resolve_active_nav_dot};
use super::turn_nav_view::{TurnNavCallbacks, TurnNavRenderParams, render_turn_nav_rail};
use super::work_group::{
    DisplayBlock, chat_item_id, find_subagent_task, has_subsequent_process_item,
};
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

use super::message_stream_types::{AiStatusBanner, MessageStreamEvent};
use crate::app::ai::output_pages::OutputPages;
use crate::app::ai::tool_output_scroll::ToolOutputSessions;

/// 单条消息块渲染所需的完整数据快照。
pub(in crate::app::ai) struct SingleBlockRenderParams<'a> {
    pub(in crate::app::ai) block_index: usize,
    pub(in crate::app::ai) item_index: usize,
    pub(in crate::app::ai) items: &'a [UiChatItem],
    pub(in crate::app::ai) blocks: &'a [DisplayBlock],
    pub(in crate::app::ai) expanded_cards: &'a HashSet<String>,
    pub(in crate::app::ai) copied_key: Option<&'a str>,
    pub(in crate::app::ai) has_active_terminal: bool,
    pub(in crate::app::ai) now: DateTime<Utc>,
    pub(in crate::app::ai) managed_tasks: &'a [UiManagedTask],
    pub(in crate::app::ai) code_callbacks: CodeBlockCallbacks,
    pub(in crate::app::ai) palette: &'a Palette,
    pub(in crate::app::ai) view: Entity<MessageStreamView>,
    pub(in crate::app::ai) tool_outputs: ToolOutputSessions,
    pub(in crate::app::ai) reduce_motion: bool,
}

/// 渲染消息流中的单条独立条目并应用组间间距。
pub(in crate::app::ai) fn render_single_stream_block(
    params: SingleBlockRenderParams<'_>,
) -> AnyElement {
    let SingleBlockRenderParams {
        block_index: b_idx,
        item_index,
        items,
        blocks,
        expanded_cards,
        copied_key,
        has_active_terminal,
        now,
        managed_tasks,
        code_callbacks,
        palette: p,
        view,
        tool_outputs,
        reduce_motion,
    } = params;
    let item = &items[item_index];
    let cid = chat_item_id(item).to_owned();
    let expanded = expanded_cards.contains(&cid);
    let full_key = format!("full-out-{cid}");
    let full_output_expanded = expanded_cards.contains(&full_key);
    let is_follow_user = b_idx > 0 && matches!(item, UiChatItem::UserText { .. });
    let after_work_group = b_idx > 0
        && matches!(blocks[b_idx - 1], DisplayBlock::WorkGroup { .. })
        && matches!(item, UiChatItem::AssistantText { .. });
    let v_exp = view.clone();
    let v_full = view.clone();
    let v_rb = view.clone();
    let v_img = view.clone();
    let v_regen = view.clone();
    let v_fork = view;
    let subagent_task = find_subagent_task(managed_tasks, item);
    let is_intermediate_narration = matches!(item, UiChatItem::AssistantText { .. })
        && has_subsequent_process_item(items, item_index);
    let item_el = render_chat_item(
        ChatItemRenderParams {
            item,
            expanded,
            full_output_expanded,
            copied_key,
            has_active_terminal,
            now,
            subagent_task,
            show_streaming_hint: true,
            show_model_meta: !is_intermediate_narration,
            p,
            tool_outputs,
            reduce_motion,
        },
        ChatItemCallbacks {
            on_toggle_expand: Rc::new(move |_, cx| {
                let id = cid.clone();
                v_exp.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::ToggleCard(id));
                });
            }),
            on_toggle_full_output: Rc::new(move |_, cx| {
                let key = full_key.clone();
                v_full.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::ToggleCard(key));
                });
            }),
            on_rollback: Rc::new(move |entry_id, _, cx| {
                v_rb.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::RollbackCheckpoint(entry_id));
                });
            }),
            on_preview_image: Rc::new(move |title, base64, _, cx| {
                v_img.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::PreviewImage { title, base64 });
                });
            }),
            on_regenerate: Rc::new(move |entry_id, _, cx| {
                v_regen.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::RegenerateMessage(entry_id));
                });
            }),
            on_fork: Rc::new(move |entry_id, _, cx| {
                v_fork.update(cx, |_, cx| {
                    cx.emit(MessageStreamEvent::ForkConversation(entry_id));
                });
            }),
            code: code_callbacks,
        },
    );
    if is_follow_user {
        div()
            .w_full()
            .pt(rems(space::SM))
            .child(item_el)
            .into_any_element()
    } else if after_work_group {
        div()
            .w_full()
            .pt(rems(space::XS))
            .child(item_el)
            .into_any_element()
    } else {
        item_el
    }
}

/// 构造供消息流代码块与工具卡片复用、向上转发事件到 [`MessageStreamView`] 的回调集合。
pub(in crate::app::ai) fn build_code_callbacks(
    view: Entity<MessageStreamView>,
    pages: OutputPages,
) -> CodeBlockCallbacks {
    let v_copy = view.clone();
    let v_send = view.clone();
    let v_snip = view.clone();
    let v_rev = view.clone();
    let v_jump = view.clone();
    let v_page = view.clone();
    let v_sub = view;
    CodeBlockCallbacks {
        on_copy: Rc::new(move |key, text, _, cx| {
            v_copy.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::CopyText { key, text });
            });
        }),
        on_send_to_terminal: Rc::new(move |command, _, cx| {
            v_send.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::SendToTerminal(command));
            });
        }),
        on_save_snippet: Rc::new(move |name, command, _, cx| {
            v_snip.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::SaveSnippet { name, command });
            });
        }),
        on_revert_remote_file: Rc::new(move |host, target, backup, _, cx| {
            v_rev.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::RevertRemoteFile {
                    host,
                    target,
                    backup,
                });
            });
        }),
        on_jump_to_terminal: Rc::new(move |host, _, cx| {
            v_jump.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::JumpToTerminal(host));
            });
        }),
        on_subagent_action: Rc::new(move |action, task_id, _, cx| {
            v_sub.update(cx, |_, cx| {
                cx.emit(MessageStreamEvent::SubagentAction { action, task_id });
            });
        }),
        pages,
        on_page: Rc::new(move |key, page, _, cx| {
            v_page.update(cx, |stream, cx| stream.set_output_page(key, page, cx));
        }),
    }
}

/// 渲染消息流底部的终态提示横幅：错误、取消与暂停使用独立配色、图标与操作。
pub(in crate::app::ai) fn render_status_banner(
    banner: &AiStatusBanner,
    continue_view: Option<Entity<MessageStreamView>>,
    p: &Palette,
) -> AnyElement {
    let (color, detail_color, icon, title, detail) = match banner {
        AiStatusBanner::Error(message) => (
            p.danger,
            p.danger,
            UiIcon::ERROR,
            rust_i18n::t!("ai.status_banner_error").to_string(),
            message.as_str(),
        ),
        AiStatusBanner::Cancelled(message) => (
            p.text.muted,
            p.text.muted,
            UiIcon::STOP,
            rust_i18n::t!("ai.status_banner_cancelled").to_string(),
            message.as_str(),
        ),
        AiStatusBanner::Paused(message) => (
            p.warning,
            p.text.muted,
            UiIcon::WARNING,
            rust_i18n::t!("ai.status_banner_paused").to_string(),
            message.as_str(),
        ),
    };
    let detail = detail.trim();
    let show_detail = !detail.is_empty() && detail != title;
    let border_color = match banner {
        AiStatusBanner::Cancelled(_) => p.stroke.subtle,
        _ => color,
    };
    let mut text_col = v_flex().flex_1().min_w_0().gap(rems(space::XXS)).child(
        div()
            .text_size(rems(typography::CAPTION))
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .child(title),
    );
    if show_detail {
        text_col = text_col.child(
            div()
                .text_size(rems(typography::CAPTION))
                .text_color(detail_color)
                .child(detail.to_owned()),
        );
    }
    let mut content = h_flex()
        .w_full()
        .min_w_0()
        .px(rems(space::SM))
        .py(rems(space::XS))
        .gap(rems(space::COMPACT))
        .items_start()
        .rounded(p.radius.md)
        .bg(if matches!(banner, AiStatusBanner::Cancelled(_)) {
            p.surface.ghost
        } else {
            p.secondary
        })
        .border_1()
        .border_color(border_color)
        .child(
            div()
                .flex_shrink_0()
                .mt(rems(space::XXS))
                .text_color(color)
                .child(AppIconElement::new(AppIcon::Ui(icon)).small()),
        )
        .child(text_col);
    if matches!(banner, AiStatusBanner::Paused(_))
        && let Some(view) = continue_view
    {
        content = content.child(
            Button::new("ai-continue-after-pause")
                .outline()
                .small()
                .child(
                    h_flex()
                        .gap(rems(space::XS))
                        .items_center()
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::RUN)).small())
                        .child(rust_i18n::t!("ai.continue_after_pause").to_string()),
                )
                .on_click(move |_, _, cx| {
                    view.update(cx, |_, cx| {
                        cx.emit(MessageStreamEvent::ContinueAfterPause);
                    });
                }),
        );
    }
    content.into_any_element()
}

/// 消息流滚动容器的装配参数。
pub(in crate::app::ai) struct StreamScrollParams<'a> {
    pub(in crate::app::ai) nav_entries: &'a [TurnNavEntry],
    pub(in crate::app::ai) scroll_handle: &'a ScrollHandle,
    pub(in crate::app::ai) following_bottom: bool,
    pub(in crate::app::ai) show_new_progress: bool,
    pub(in crate::app::ai) active_nav_dot: Option<usize>,
    pub(in crate::app::ai) hovered_nav_dot: Option<usize>,
    pub(in crate::app::ai) nav_overview_open: bool,
    pub(in crate::app::ai) conversation_title: Option<&'a str>,
    pub(in crate::app::ai) top_visible_block: usize,
    pub(in crate::app::ai) p: &'a Palette,
}

/// 将消息流滚动列表与左侧轮次导航导轨及悬浮「回到底部」按钮组合为完整容器。
pub(in crate::app::ai) fn wrap_stream_with_nav_and_scroll(
    msg_list: AnyElement,
    params: StreamScrollParams<'_>,
    view: Entity<MessageStreamView>,
) -> Div {
    let StreamScrollParams {
        nav_entries,
        scroll_handle,
        following_bottom,
        show_new_progress,
        active_nav_dot,
        hovered_nav_dot,
        nav_overview_open,
        conversation_title,
        top_visible_block,
        p,
    } = params;
    let auto_following = following_bottom;
    if auto_following {
        scroll_handle.scroll_to_bottom();
    }
    let max_y = scroll_handle.max_offset().y;
    let off_y = -scroll_handle.offset().y;
    let show_scroll_bottom = !auto_following && max_y > px(40.0) && (max_y - off_y) > px(40.0);

    let body_row = h_flex()
        .flex_1()
        .w_full()
        .h_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(msg_list);

    let mut wrapper = v_flex()
        .relative()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(body_row);
    // 轮次导航圆点改为绝对定位贴合左边缘，且仅在对话满两轮时展示，避免单轮孤立黑点。
    if nav_entries.len() >= 2 {
        let computed_dot =
            resolve_active_nav_dot(nav_entries, top_visible_block, !show_scroll_bottom);
        let active_dot = active_nav_dot.or(computed_dot);
        let v_nav = view.clone();
        let v_hover = view.clone();
        let v_overview = view.clone();
        let rail = render_turn_nav_rail(
            TurnNavRenderParams {
                entries: nav_entries,
                active_idx: active_dot,
                hovered_idx: hovered_nav_dot,
                overview_open: nav_overview_open,
                conversation_title,
                p,
            },
            TurnNavCallbacks {
                on_jump: move |dot_idx: usize, block_idx: usize, _: &mut Window, cx: &mut App| {
                    v_nav.update(cx, |this, cx| {
                        this.hovered_nav_dot = None;
                        this.nav_overview_open = false;
                        this.jump_to_nav_dot(dot_idx, block_idx, cx);
                    });
                },
                on_hover_dot: move |idx: Option<usize>, _: &mut Window, cx: &mut App| {
                    v_hover.update(cx, |this, cx| {
                        if this.hovered_nav_dot != idx {
                            this.hovered_nav_dot = idx;
                            if idx.is_some() {
                                this.nav_overview_open = false;
                            }
                            cx.notify();
                        }
                    });
                },
                on_toggle_overview: move |open: bool, _: &mut Window, cx: &mut App| {
                    v_overview.update(cx, |this, cx| {
                        if this.nav_overview_open != open {
                            this.nav_overview_open = open;
                            if open {
                                this.hovered_nav_dot = None;
                            }
                            cx.notify();
                        }
                    });
                },
            },
        );
        wrapper = wrapper.child(div().absolute().left_0().top_0().bottom_0().child(rail));
    }
    if show_scroll_bottom {
        wrapper = wrapper.child(render_scroll_bottom_button(
            p,
            show_new_progress,
            move |_, cx| {
                view.update(cx, |this, cx| {
                    this.reset_and_scroll_bottom(cx);
                });
            },
        ));
    }
    wrapper
}
