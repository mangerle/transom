//! 弹窗栈影子记录、对账、压栈与取消/提交动作。

use super::body::ModalBody;
use super::*;

pub(super) fn cancel_modal(
    app: &Entity<AppShell>,
    kind: ModalKind,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let closed = app.update(cx, |shell, cx| kind.cancel(&mut shell.state, window, cx));
    app.update(cx, |shell, cx| {
        if closed {
            shell.state.ui.open_modals.drop(kind);
        }
        cx.notify();
    });
    closed
}

pub(super) fn commit_modal(
    app: &Entity<AppShell>,
    kind: ModalKind,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let closed = app.update(cx, |shell, cx| kind.commit(&mut shell.state, window, cx));
    app.update(cx, |shell, cx| {
        if closed {
            shell.state.ui.open_modals.drop(kind);
        }
        cx.notify();
    });
    closed
}

pub(super) fn close_layer(app: &Entity<AppShell>, kind: ModalKind, cx: &mut App) {
    app.update(cx, |shell, cx| {
        shell.state.ui.open_modals.drop(kind);
        cx.notify();
    });
}

/// 摘除指定种类影子层并按 `DialogId` 精准关闭容器弹窗（若 ID 尚未写回则退回弹栈关闭）。
pub(super) fn close_layer_and_dialog(
    app: &Entity<AppShell>,
    kind: ModalKind,
    window: &mut Window,
    cx: &mut App,
) {
    let dialog_id = app.update(cx, |shell, cx| {
        let id = shell.state.ui.open_modals.take_by_kind(kind);
        cx.notify();
        id
    });
    if let Some(id) = dialog_id {
        window.close_dialog_by_id(id, cx);
    } else {
        window.close_dialog(cx);
    }
}

#[derive(Default)]
pub(crate) struct OpenModals {
    /// 每层记录：种类、容器弹窗 ID、弹窗体实体、打开时的文本基线。
    layers: Vec<ModalLayer>,
}

/// 影子栈的一层。
pub(crate) struct ModalLayer {
    kind: ModalKind,
    /// 容器 `open_dialog` / `open_alert_dialog` 返回的 ID；在 `defer` 真正压栈前为 `None`。
    dialog_id: Option<DialogId>,
    body: Entity<ModalBody>,
    /// 打开那一刻的文本项快照，脏判定与它比对。
    baseline: Vec<String>,
}

impl OpenModals {
    /// 摘掉某一层影子记录（容器已自行弹栈、或即将由调用方弹栈时调用）。
    pub(super) fn drop(&mut self, kind: ModalKind) {
        if let Some(index) = self.layers.iter().position(|layer| layer.kind == kind) {
            self.layers.remove(index);
        }
    }

    /// 摘掉某一层并返回其容器 `DialogId`，供按 ID 精准关闭。
    pub(super) fn take_by_kind(&mut self, kind: ModalKind) -> Option<DialogId> {
        let index = self.layers.iter().position(|layer| layer.kind == kind)?;
        self.layers.remove(index).dialog_id
    }

    /// 为指定种类记录容器返回的 `DialogId`。
    pub(super) fn set_dialog_id(&mut self, kind: ModalKind, dialog_id: DialogId) {
        if let Some(layer) = self.layers.iter_mut().find(|layer| layer.kind == kind) {
            layer.dialog_id = Some(dialog_id);
        }
    }

    /// 取某一层的文本基线；该层不存在时返回空切片（此时脏判定恒为假）。
    pub(super) fn baseline(&self, kind: ModalKind) -> &[String] {
        self.layers
            .iter()
            .find(|layer| layer.kind == kind)
            .map_or(&[][..], |layer| layer.baseline.as_slice())
    }
}

/// 当前应当打开的弹窗栈，按层序由下到上。
fn desired_modal_stack(app_state: &AppState, cx: &App) -> Vec<ModalKind> {
    super::registry::ordered_kinds()
        .filter(|kind| kind.is_open(app_state, cx))
        .collect()
}

/// 把容器弹窗栈对账到期望栈。
///
/// 为什么放在渲染里而不是各个开关点：状态变更入口分散在菜单、快捷键、
/// 拖放与异步回调等二十多处，逐个补开关必然漏；渲染是唯一的汇聚点。
/// 为什么要 `defer`：`open_dialog` 会移交焦点并通知组件层，在渲染过程中
/// 改这些状态会踩借用与重入，延到绘制之后再执行。
pub(crate) fn reconcile_dialogs(
    app_state: &mut AppState,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let desired = desired_modal_stack(app_state, cx);
    let actual: Vec<ModalKind> = app_state
        .ui
        .open_modals
        .layers
        .iter()
        .map(|layer| layer.kind)
        .collect();
    if desired == actual {
        return;
    }

    // 移除任意层（含中间层）且剩余层仍是期望栈前缀时，仅按 DialogId 精准关闭
    // 被移除的层并追加新尾部，避免无关弹窗跟着闪烁；只有确实向中间插入新层时，
    // 才退回关闭公共前缀之后的尾部并按期望顺序重开。
    let kept_kinds: Vec<ModalKind> = actual
        .iter()
        .copied()
        .filter(|kind| desired.contains(kind))
        .collect();
    let app = cx.entity().clone();
    let (to_close, missing): (Vec<Option<DialogId>>, Vec<ModalKind>) =
        if desired.starts_with(&kept_kinds) {
            let mut closing = Vec::new();
            let mut retained = Vec::with_capacity(app_state.ui.open_modals.layers.len());
            for layer in app_state.ui.open_modals.layers.drain(..) {
                if desired.contains(&layer.kind) {
                    retained.push(layer);
                } else {
                    closing.push(layer.dialog_id);
                }
            }
            app_state.ui.open_modals.layers = retained;
            (closing, desired[kept_kinds.len()..].to_vec())
        } else {
            let common = desired
                .iter()
                .zip(actual.iter())
                .take_while(|(want, have)| want == have)
                .count();
            let closing = app_state
                .ui
                .open_modals
                .layers
                .drain(common..)
                .map(|layer| layer.dialog_id)
                .collect();
            (closing, desired[common..].to_vec())
        };

    let deferred_app = app.clone();
    let deferred_missing = missing.clone();
    window.defer(cx, move |window, cx| {
        for dialog_id in to_close {
            if let Some(id) = dialog_id {
                window.close_dialog_by_id(id, cx);
            } else {
                window.close_dialog(cx);
            }
        }
        for kind in deferred_missing {
            deferred_app.update(cx, |shell, cx| {
                push_dialog(&mut shell.state, kind, window, cx)
            });
        }
    });
    // 影子栈先按期望落定：延后执行的那批开关完成后即与之一致。
    for kind in missing {
        // 基线在开弹窗这一刻取：此后任何文本变化都算未提交内容。
        let baseline = kind.field_values(app_state, cx);
        let body_app = app.clone();
        let body = cx.new(move |cx| {
            let observe = cx.observe(&body_app, move |_, _, cx| cx.notify());
            ModalBody {
                kind,
                app: body_app,
                pending_focus: true,
                _observe: observe,
            }
        });
        app_state.ui.open_modals.layers.push(ModalLayer {
            kind,
            dialog_id: None,
            body,
            baseline,
        });
    }
}

/// 压入一层弹窗：外壳只负责容器属性，内容交给弹窗体。
fn push_dialog(
    app_state: &mut AppState,
    kind: ModalKind,
    window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let Some(body) = app_state
        .ui
        .open_modals
        .layers
        .iter()
        .find(|layer| layer.kind == kind)
        .map(|layer| layer.body.clone())
    else {
        log::error!("弹窗对账失序：种类 {:?} 缺少弹窗体实体，跳过这一层", kind);
        return;
    };
    let app = cx.entity().clone();
    let width = kind.spec(window).width;
    let dialog_id = if kind.uses_alert_dialog() {
        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let cancel_app = app.clone();
            let commit_app = app.clone();

            alert
                .width(width)
                .entrance(DialogEntrance::None)
                // 各领域已经渲染了带具体动作文案的页脚；空 footer 只用于
                // 关闭 AlertDialog 的默认 OK 页脚，避免出现第二组按钮。
                .footer(div())
                .child(body.clone())
                .on_cancel(move |_, window, cx| {
                    let closed = cancel_modal(&cancel_app, kind, window, cx);
                    if closed {
                        close_layer(&cancel_app, kind, cx);
                    }
                    closed
                })
                .on_ok(move |_, window, cx| {
                    let closed = commit_modal(&commit_app, kind, window, cx);
                    if closed {
                        close_layer(&commit_app, kind, cx);
                    }
                    closed
                })
        })
    } else {
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let cancel_app = app.clone();
            let commit_app = app.clone();

            let dialog = dialog.w(width).max_w(width);
            // 差异查看器占视口高度的大部分，垂直居中比固定顶部偏移更稳定；
            // 短表单仍沿用组件库的默认上沿位置，避免视觉重心整体下坠。
            let dialog = if kind == ModalKind::DiffViewer {
                dialog.centered()
            } else {
                dialog
            };
            dialog
                // 普通表单弹窗保留可见关闭件；危险决策走上面的 AlertDialog。
                .close_button(true)
                // 容器遮罩按 `window_paddings` 内缩定位：客户端装饰下实测内缩
                // 20px，会把压暗层上沿留在自绘顶栏中部。压暗改由宿主画满窗面，
                // 见 `crate::dialog_host::dialog_dim`。
                .overlay(false)
                .overlay_closable(false)
                .entrance(DialogEntrance::None)
                .child(body.clone())
                .on_cancel(move |_, window, cx| {
                    let closed = cancel_modal(&cancel_app, kind, window, cx);
                    if closed {
                        close_layer(&cancel_app, kind, cx);
                    }
                    closed
                })
                .on_ok(move |_, window, cx| {
                    let closed = commit_modal(&commit_app, kind, window, cx);
                    if closed {
                        close_layer(&commit_app, kind, cx);
                    }
                    closed
                })
        })
    };
    app_state.ui.open_modals.set_dialog_id(kind, dialog_id);
}

/// 弹窗栈的压暗层：只负责视觉压暗与命中阻断，不承载弹窗本体。
///
/// 为什么要在宿主这一侧画：弹窗层由组件库在窗口根上渲染，其遮罩按窗口
/// 内缩定位，客户端装饰下实测四周各留 20px；而应用顶栏从窗面 y=0 起画，
/// 于是压暗层上沿正好卡在顶栏中间。宿主元素铺满整个窗面，层序在编辑面板
/// 之上、弹窗层之下，与迁移前的自绘遮罩一致。
pub(crate) fn dialog_dim(app_state: &AppState, p: &Palette) -> Option<AnyElement> {
    if app_state.ui.open_modals.layers.is_empty() {
        return None;
    }
    Some(
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(p.overlay)
            // 与迁移前一致：阻断下层命中测试，否则点弹窗会同时触发终端与
            // 文件列表的鼠标处理并抢走焦点。点遮罩本身不做关闭动作（已拍板）。
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .into_any_element(),
    )
}
