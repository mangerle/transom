use std::cell::OnceCell;
use std::rc::Rc;

use gpui_kit::component::Root;
use gpui_kit::{
    AppContext, Entity, ScrollDelta, ScrollEvent, Size, TestAppContext, init, point, px,
};

use super::super::MessageStreamView;
use crate::app::ai::message_stream_types::MessageStreamSnapshot;
use crate::app::ai::state::{ConversationViewState, UiChatItem};

fn assistant_message(index: usize) -> UiChatItem {
    UiChatItem::AssistantText {
        id: format!("assistant-{index}"),
        text: "回复".to_owned(),
        model: None,
        tokens_per_sec: None,
        streaming: false,
        cached_segments: None,
    }
}

#[test]
fn explicit_scroll_bottom_targets_tail_after_run_finished() {
    let app = TestAppContext::single();
    let view = app.update(|cx| cx.new(MessageStreamView::new));
    app.update(|cx| {
        view.update(cx, |view, cx| {
            let items = (0..20).map(assistant_message).collect();
            view.replace_items_with_state(items, ConversationViewState::default(), cx);
            view.is_running = false;
            view.auto_scroll_locked = false;
            view.scroll_handle.set_offset(point(px(0.0), px(-300.0)));

            view.reset_and_scroll_bottom(cx);
            let window = view.resolve_virtual_window(px(200.0));

            assert!(view.scroll_to_bottom_request.is_some());
            assert_eq!(window.viewport_top, px(1180.0));
            assert_eq!(window.bottom_spacer, px(0.0));
            assert_eq!(window.top_visible_block, Some(17));

            let reading = view.reading_state();
            assert_eq!(reading.anchor_block_id.as_deref(), Some("assistant-19"));
            assert_eq!(reading.anchor_offset_y, 69.0);
            assert_eq!(reading.scroll_offset_y, 1180.0);

            let user_scroll = ScrollEvent {
                delta: ScrollDelta::Pixels(point(px(0.0), px(10.0))),
                ..Default::default()
            };
            view.handle_scroll_event(&user_scroll, cx);
            assert!(view.scroll_to_bottom_request.is_none());
            assert!(view.auto_scroll_locked);
        });
    });
}

#[test]
fn scroll_bottom_request_completion_ignores_stale_id() {
    let app = TestAppContext::single();
    let view = app.update(|cx| cx.new(MessageStreamView::new));
    app.update(|cx| {
        view.update(cx, |view, _| {
            view.is_running = false;
            view.auto_scroll_locked = false;

            view.request_scroll_bottom();
            let first_id = view
                .scroll_to_bottom_request
                .expect("应生成首次贴底请求序号");
            view.request_scroll_bottom();
            let second_id = view
                .scroll_to_bottom_request
                .expect("应生成更新贴底请求序号");
            assert_ne!(first_id, second_id);

            view.complete_scroll_bottom_request(first_id);
            assert_eq!(view.scroll_to_bottom_request, Some(second_id));
            assert!(view.follows_bottom());

            view.complete_scroll_bottom_request(second_id);
            assert!(view.scroll_to_bottom_request.is_none());
            assert!(!view.follows_bottom());
        });
    });
}

#[test]
fn sync_snapshot_scroll_to_bottom_and_empty_reading_state_stay_consistent() {
    let app = TestAppContext::single();
    let view = app.update(|cx| cx.new(MessageStreamView::new));
    app.update(|cx| {
        view.update(cx, |view, cx| {
            view.scroll_handle.set_offset(point(px(0.0), px(-300.0)));
            let snap = MessageStreamSnapshot {
                is_running: false,
                run_started_at: None,
                active_stage: None,
                run_state: None,
                status_banner: None,
                copied_key: None,
                has_active_terminal: false,
                active_acp: None,
                managed_tasks: Vec::new(),
                conversation_title: None,
            };
            view.sync_snapshot(snap, false, true, cx);
            assert!(view.scroll_to_bottom_request.is_some());

            let empty_reading = view.reading_state();
            assert_eq!(empty_reading.scroll_offset_y, 0.0);
            assert_eq!(empty_reading.anchor_block_id, None);
        });
    });
}

struct StreamHost {
    view: gpui_kit::Entity<MessageStreamView>,
}

impl gpui_kit::Render for StreamHost {
    fn render(
        &mut self,
        _window: &mut gpui_kit::Window,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        use gpui_kit::{ParentElement, Styled, div};
        div()
            .w(px(800.0))
            .h(px(400.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(self.view.clone())
    }
}

#[test]
fn scrolling_up_from_bottom_preserves_top_spacer_and_does_not_jump_to_top() {
    let mut app = TestAppContext::single();
    app.update(init);
    let view_slot: Rc<OnceCell<Entity<MessageStreamView>>> = Rc::new(OnceCell::new());
    let (_, cx) = {
        let view_slot = Rc::clone(&view_slot);
        app.add_window_view(move |window, cx| {
            let view = cx.new(MessageStreamView::new);
            view.update(cx, |view, cx| {
                let items = (0..60).map(assistant_message).collect();
                view.replace_items_with_state(items, ConversationViewState::default(), cx);
                view.reset_and_scroll_bottom(cx);
            });
            let _ = view_slot.set(view.clone());
            let host = cx.new(|_| StreamHost { view });
            Root::new(host, window, cx)
        })
    };
    let view = view_slot.get().expect("消息流实体应已创建").clone();
    cx.simulate_resize(Size {
        width: px(800.0),
        height: px(400.0),
    });
    for _ in 0..8 {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    }

    let (before_max, before_off, before_bounds, before_top_block, pending) =
        view.read_with(cx, |view, _| {
            let max_y = f32::from(view.scroll_handle.max_offset().y);
            let off_y = -f32::from(view.scroll_handle.offset().y);
            let bounds = view.scroll_handle.bounds();
            let top_block = view
                .last_layout
                .as_ref()
                .and_then(|l| l.anchor_at(px(off_y)));
            (
                max_y,
                off_y,
                bounds,
                top_block.map(|a| a.block_id),
                view.scroll_to_bottom_request,
            )
        });
    assert!(
        before_max > 2000.0,
        "虚拟滚动最大偏移应包含顶部占位高度，实际为 {before_max} (bounds={before_bounds:?})"
    );
    assert!(
        (before_max - before_off).abs() < 2.0,
        "贴底完成后实际滚动位置应位于底部: max={before_max}, off={before_off}"
    );
    assert!(
        before_top_block.is_some(),
        "贴底完成后布局快照应包含底部锚点"
    );
    assert!(pending.is_none(), "贴底稳定后不应残留贴底请求: {pending:?}");

    let wheel_up = ScrollEvent {
        position: point(px(400.0), px(200.0)),
        delta: ScrollDelta::Pixels(point(px(0.0), px(40.0))),
        ..Default::default()
    };
    cx.simulate_event(wheel_up);
    for _ in 0..4 {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_next_frame(cx);
        });
        cx.run_until_parked();
    }

    let (after_off, after_max, still_pending) = view.read_with(cx, |view, _| {
        (
            -f32::from(view.scroll_handle.offset().y),
            f32::from(view.scroll_handle.max_offset().y),
            view.scroll_to_bottom_request.is_some(),
        )
    });
    assert!(!still_pending, "向上滚动后不应残留贴底请求");
    assert!(
        after_max > 2000.0 && after_off > before_off - 120.0,
        "在底部向上滚动一下不应跳到顶部: before={before_off}, after={after_off}, max={after_max}"
    );
}
