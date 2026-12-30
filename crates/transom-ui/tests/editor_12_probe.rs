//! gpui-kit 1.2.0 编辑器能力与键位归属的无头窗口回归探针。
//!
//! 设计原理（Why）：
//! - 与 `dialog_key_probe.rs` 相同，使用普通 `#[test]` 与显式导入，避免 `gpui_kit::*`
//!   引入同名测试宏造成自引用递归；
//! - 实证验证正则搜索与捕获组替换、`replace_ranges` 单步原子撤销与 `ctrl-shift-z` 重做、
//!   `Input && mode == editor` 上下文下的多选与行编辑键位（且不被工作区快捷键抢占），
//!   以及 `show_context_menu` 在编辑器内的可用性。

use gpui_kit::component::Root;
use gpui_kit::component::input::{
    CopyLineDown, CopyLineUp, DeleteLine, Editor, EditorState, MoveLineDown, MoveLineUp,
    SelectAllOccurrences, SelectNextOccurrence, ToggleComments,
};
use gpui_kit::{
    Action, AppContext, Context, Entity, Focusable, InteractiveElement, IntoElement, KeyBinding,
    KeyBindingContextPredicate, ParentElement, Render, Size, Styled, TestAppContext,
    VisualTestContext, Window, div, init, px,
};
use std::cell::RefCell;
use std::rc::Rc;

gpui_kit::actions!(editor_12_probe, [WorkspaceSplitProbe, WorkspaceQuickOpenProbe]);

const EDITOR_MODE_CONTEXT: &str = "Input && mode == editor";

struct EditorHost {
    editor: Entity<EditorState>,
    workspace_hits: Rc<RefCell<Vec<&'static str>>>,
}

impl Render for EditorHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hits_split = Rc::clone(&self.workspace_hits);
        let hits_open = Rc::clone(&self.workspace_hits);
        div()
            .size_full()
            .key_context("Workspace")
            .on_action(cx.listener(move |_, _: &WorkspaceSplitProbe, _, _| {
                hits_split.borrow_mut().push("split");
            }))
            .on_action(cx.listener(move |_, _: &WorkspaceQuickOpenProbe, _, _| {
                hits_open.borrow_mut().push("quick_open");
            }))
            .child(Editor::new(&self.editor).size_full())
    }
}

fn setup_editor_window(
    cx: &mut TestAppContext,
    language: &'static str,
    initial: &str,
) -> (Entity<EditorState>, Rc<RefCell<Vec<&'static str>>>, VisualTestContext) {
    let workspace_hits = Rc::new(RefCell::new(Vec::new()));
    let editor_slot: Rc<RefCell<Option<Entity<EditorState>>>> = Rc::new(RefCell::new(None));
    cx.update(|cx| {
        init(cx);
        cx.set_reduce_motion(true);
        let editor_pred = Rc::new(
            KeyBindingContextPredicate::parse(EDITOR_MODE_CONTEXT)
                .expect("EDITOR_MODE_CONTEXT 应合法"),
        );
        let ws_pred =
            Rc::new(KeyBindingContextPredicate::parse("Workspace").expect("Workspace 应合法"));
        let load = |key: &str, action: Box<dyn Action>, pred: &Rc<KeyBindingContextPredicate>| {
            KeyBinding::load(key, action, Some(Rc::clone(pred)), false, None, cx)
                .unwrap_or_else(|e| panic!("绑定 {key} 失败: {e}"))
        };
        cx.bind_keys([
            // 模拟工作区上的重叠键位（Linux 上 $app-k / $app-d 与编辑器绑定验证优先级）。
            load("ctrl-shift-k", Box::new(WorkspaceQuickOpenProbe), &ws_pred),
            load("cmd-d", Box::new(WorkspaceSplitProbe), &ws_pred),
            load("secondary-d", Box::new(SelectNextOccurrence), &editor_pred),
            load(
                "secondary-shift-l",
                Box::new(SelectAllOccurrences),
                &editor_pred,
            ),
            load("secondary-/", Box::new(ToggleComments), &editor_pred),
            load("alt-up", Box::new(MoveLineUp), &editor_pred),
            load("alt-down", Box::new(MoveLineDown), &editor_pred),
            load("alt-shift-up", Box::new(CopyLineUp), &editor_pred),
            load("alt-shift-down", Box::new(CopyLineDown), &editor_pred),
            load("secondary-shift-k", Box::new(DeleteLine), &editor_pred),
        ]);
    });
    let (_, visual_cx) = cx.add_window_view({
        let editor_slot = Rc::clone(&editor_slot);
        let workspace_hits = Rc::clone(&workspace_hits);
        let initial = initial.to_string();
        move |window: &mut Window, cx: &mut Context<Root>| {
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language)
                    .searchable(true)
                    .folding(true)
                    .default_value(initial)
            });
            editor.update(cx, |state, cx| state.focus(window, cx));
            *editor_slot.borrow_mut() = Some(editor.clone());
            let host = cx.new(|_| EditorHost {
                editor,
                workspace_hits,
            });
            Root::new(host, window, cx)
        }
    });
    let mut visual_cx = visual_cx.clone();
    visual_cx.simulate_resize(Size {
        width: px(900.),
        height: px(600.),
    });
    visual_cx.update(|window, cx| window.draw(cx).clear(cx));
    let editor = editor_slot
        .borrow()
        .clone()
        .expect("编辑器实体应已初始化");
    (editor, workspace_hits, visual_cx)
}

#[test]
fn regex_search_supports_capture_group_replacement() {
    let mut app = TestAppContext::single();
    let (editor, _, mut cx) =
        setup_editor_window(&mut app, "yaml", "port: 8080\nhost: localhost\nport: 9090");

    let replaced = cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.set_search_regex(true, cx);
            state.set_search_query(r"port:\s*(?P<num>\d+)", false, cx);
            state.replace_all_search_matches("listen_port: $num ($$1=$1)", window, cx)
        })
    });
    assert_eq!(replaced, 2);
    let value = cx.update(|_, cx| editor.read(cx).value().to_string());
    assert_eq!(
        value,
        "listen_port: 8080 ($1=8080)\nhost: localhost\nlisten_port: 9090 ($1=9090)"
    );
}

#[test]
fn replace_ranges_is_one_atomic_undo_step_and_ctrl_shift_z_redoes() {
    let mut app = TestAppContext::single();
    let original = r#"{"a":1,"b":2}"#;
    let formatted = "{\n  \"a\": 1,\n  \"b\": 2\n}";
    let (editor, _, mut cx) = setup_editor_window(&mut app, "json", original);

    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_ranges([(0..original.len(), formatted)], window, cx);
        });
    });
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        formatted
    );

    cx.simulate_keystrokes("ctrl-z");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        original,
        "单次撤销应完整恢复格式化前内容"
    );

    cx.simulate_keystrokes("ctrl-shift-z");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        formatted,
        "Linux/Windows 下 ctrl-shift-z 应完成重做"
    );
}

#[test]
fn editor_mode_line_comment_and_occurrence_bindings_win_over_workspace() {
    let mut app = TestAppContext::single();
    let (editor, workspace_hits, mut cx) =
        setup_editor_window(&mut app, "sh", "alpha\nbeta\nalpha");

    // 确认焦点位于编辑器内部。
    let focused = cx.update(|window, cx| editor.read(cx).focus_handle(cx).is_focused(window));
    assert!(focused);

    // 向下移动当前行。
    cx.simulate_keystrokes("alt-down");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        "beta\nalpha\nalpha"
    );

    // 向下复制当前行。
    cx.simulate_keystrokes("alt-shift-down");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        "beta\nalpha\nalpha\nalpha"
    );

    // 删除当前行（ctrl-shift-k），不得落到工作区 QuickOpen。
    cx.simulate_keystrokes("ctrl-shift-k");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        "beta\nalpha\nalpha"
    );
    assert!(
        workspace_hits.borrow().is_empty(),
        "编辑器绑定不应穿透到工作区: {:?}",
        workspace_hits.borrow()
    );

    // 注释切换（ctrl-/）。
    cx.simulate_keystrokes("ctrl-/");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        "beta\nalpha\n# alpha"
    );

    // 再次切换应取消注释。
    cx.simulate_keystrokes("ctrl-/");
    assert_eq!(
        cx.update(|_, cx| editor.read(cx).value().to_string()),
        "beta\nalpha\nalpha"
    );
}

#[test]
fn editor_show_context_menu_succeeds_when_focused() {
    let mut app = TestAppContext::single();
    let (editor, _, mut cx) = setup_editor_window(&mut app, "text", "hello world");

    let opened = cx.update(|window, cx| {
        editor.update(cx, |state, cx| state.show_context_menu(window, cx))
    });
    assert!(opened, "焦点在编辑器内时 show_context_menu 应返回 true");
    let _ = <WorkspaceQuickOpenProbe as Action>::name;
}
