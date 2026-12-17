//! 等待首个模型增量期间的独立占位视图实体。
//!
//! 设计原理（Why）：等待阶段需要每秒更新已耗时文案，但不能因此每秒重绘整条
//! 消息流。将占位行拆为独立 GPUI 实体并持有单一计时任务，计时刷新只重绘本行；
//! 首个流式块或进行中工作组出现后立即隐藏并中止计时任务。

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use transom_core::{AiRunStage, AiRunState};
use transom_ui_icons::{AppIcon, AppIconElement, UiIcon};

use super::stage::{run_state_label, stage_label};
use crate::app::ai::activity::activity_indicator;
use crate::palette::Palette;
use crate::theme::tokens::{space, typography};

/// 慢响应提示档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlowWaitHint {
    None,
    /// 超过 10 秒：提示等待时间较长。
    Slow,
    /// 超过 30 秒的普通阶段：提示仍在等待，可选择停止。
    StillWaiting,
    /// 超过 30 秒的 ACP 启动/恢复阶段：提示检查 ACP Agent 状态。
    CheckAcp,
}

fn slow_wait_hint(stage: Option<&AiRunStage>, elapsed_secs: u64) -> SlowWaitHint {
    if elapsed_secs < 10 || matches!(stage, Some(AiRunStage::AwaitingApproval { .. })) {
        return SlowWaitHint::None;
    }
    if elapsed_secs < 30 {
        return SlowWaitHint::Slow;
    }
    if matches!(
        stage,
        Some(AiRunStage::StartingAcpAgent | AiRunStage::RestoringAcpSession)
    ) {
        SlowWaitHint::CheckAcp
    } else {
        SlowWaitHint::StillWaiting
    }
}

/// 首字到达前展示思考骨架占位的阶段判定；结算、取消确认与终态阶段不展示。
fn stage_shows_skeleton(stage: Option<&AiRunStage>, run_state: Option<&AiRunState>) -> bool {
    if matches!(
        run_state,
        Some(
            AiRunState::Cancelling
                | AiRunState::AwaitingSettlement
                | AiRunState::Completed
                | AiRunState::Failed
                | AiRunState::Paused
                | AiRunState::Interrupted
        )
    ) {
        return false;
    }
    matches!(
        stage,
        None | Some(
            AiRunStage::PreparingContext
                | AiRunStage::StartingAcpAgent
                | AiRunStage::RestoringAcpSession
                | AiRunStage::WaitingModel
                | AiRunStage::Thinking
        )
    )
}

/// 渲染首字前的呼吸骨架行，减少等待空白感；减少动态效果时由动画引擎固定为静态帧。
fn render_thinking_skeleton(p: &Palette, reduce_motion: bool) -> AnyElement {
    let mut col = v_flex()
        .w_full()
        .pl(rems(space::SM))
        .gap(rems(space::COMPACT));
    for (idx, ratio) in [0.72f32, 0.9, 0.54].into_iter().enumerate() {
        let base = div()
            .w(relative(ratio))
            .h(rems(space::SM))
            .rounded(p.radius.sm)
            .bg(p.tone.primary_subtle);
        let bar = if reduce_motion {
            base.opacity(0.6).into_any_element()
        } else {
            let id = SharedString::from(format!("ai-pending-skeleton-{idx}"));
            base.with_animation(
                id,
                Animation::new(Duration::from_millis(1200)).repeat(),
                move |el, delta| {
                    let wave = (delta * std::f32::consts::PI).sin();
                    el.opacity(0.45 + 0.35 * wave)
                },
            )
            .into_any_element()
        };
        col = col.child(bar);
    }
    col.into_any_element()
}

/// 占位行停止按钮点击回调。
pub(in crate::app::ai) type StopCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// 占位视图每次同步所需的运行态数据。
pub(in crate::app::ai) struct PendingReplySync {
    pub(in crate::app::ai) active: bool,
    pub(in crate::app::ai) stage: Option<AiRunStage>,
    pub(in crate::app::ai) run_state: Option<AiRunState>,
    pub(in crate::app::ai) started_at: Option<Instant>,
    pub(in crate::app::ai) on_stop: Option<StopCallback>,
}

/// 独立的等待回复占位实体。
pub(in crate::app::ai) struct PendingReplyView {
    active: bool,
    stage: Option<AiRunStage>,
    run_state: Option<AiRunState>,
    started_at: Option<Instant>,
    on_stop: Option<StopCallback>,
    ticker: Option<Task<()>>,
}

impl PendingReplyView {
    pub(in crate::app::ai) fn new() -> Self {
        Self {
            active: false,
            stage: None,
            run_state: None,
            started_at: None,
            on_stop: None,
            ticker: None,
        }
    }

    /// 同步占位可见性、阶段、起始时间与停止回调。
    pub(in crate::app::ai) fn sync(&mut self, state: PendingReplySync, cx: &mut Context<Self>) {
        if !state.active {
            let changed = self.active || self.ticker.is_some();
            self.active = false;
            self.stage = None;
            self.run_state = None;
            self.started_at = None;
            self.on_stop = None;
            self.ticker = None;
            if changed {
                cx.notify();
            }
            return;
        }
        let changed =
            !self.active || self.stage != state.stage || self.run_state != state.run_state;
        self.active = true;
        self.stage = state.stage;
        self.run_state = state.run_state;
        self.started_at = state.started_at;
        self.on_stop = state.on_stop;
        self.ensure_ticker(cx);
        if changed {
            cx.notify();
        }
    }

    fn ensure_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker.is_some() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep_running = this
                    .update(cx, |this, cx| {
                        if !this.active {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        }));
    }

    fn render_hint(&self, elapsed_secs: u64, p: &Palette) -> Option<AnyElement> {
        let hint = match slow_wait_hint(self.stage.as_ref(), elapsed_secs) {
            SlowWaitHint::None => return None,
            SlowWaitHint::Slow => rust_i18n::t!("ai.stage_wait_slow_10").to_string(),
            SlowWaitHint::StillWaiting => rust_i18n::t!("ai.stage_wait_slow_30").to_string(),
            SlowWaitHint::CheckAcp => rust_i18n::t!("ai.stage_wait_slow_acp_30").to_string(),
        };
        Some(
            div()
                .pl(rems(space::SM))
                .text_size(rems(typography::CAPTION))
                .text_color(p.warning)
                .child(hint)
                .into_any_element(),
        )
    }

    fn render_stop_button(&self) -> Option<AnyElement> {
        if matches!(
            self.run_state,
            Some(
                AiRunState::Cancelling
                    | AiRunState::AwaitingSettlement
                    | AiRunState::Completed
                    | AiRunState::Failed
                    | AiRunState::Paused
                    | AiRunState::Interrupted
            )
        ) {
            return None;
        }
        let on_stop = self.on_stop.clone()?;
        let label = rust_i18n::t!("ai.stop").to_string();
        Some(
            Button::new("ai-pending-stop")
                .ghost()
                .xsmall()
                .accessibility_label(label.clone())
                .tooltip(label.clone())
                .child(
                    h_flex()
                        .gap(rems(space::XS))
                        .items_center()
                        .child(AppIconElement::new(AppIcon::Ui(UiIcon::STOP)).small())
                        .child(label),
                )
                .on_click(move |_, window, cx| on_stop(window, cx))
                .into_any_element(),
        )
    }
}

impl Render for PendingReplyView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.active {
            return div().into_any_element();
        }
        let p = Palette::from(cx);
        let reduce_motion = cx.reduce_motion();
        let elapsed_secs = self
            .started_at
            .map(|started| started.elapsed().as_secs())
            .unwrap_or(0);
        let lifecycle_label = match self.run_state {
            Some(state @ AiRunState::Cancelling) | Some(state @ AiRunState::AwaitingSettlement) => {
                run_state_label(&state)
            }
            Some(state @ AiRunState::Accepted) if self.stage.is_none() => run_state_label(&state),
            _ => None,
        };
        let label = lifecycle_label
            .or_else(|| self.stage.as_ref().map(stage_label))
            .unwrap_or_else(|| rust_i18n::t!("ai.working_default").to_string());
        let mut header = h_flex()
            .w_full()
            .gap(rems(space::SM))
            .items_center()
            .child(activity_indicator(reduce_motion, true, p.primary))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.muted)
                    .child(label),
            );
        if elapsed_secs > 0 {
            header = header.child(
                div()
                    .flex_shrink_0()
                    .text_size(rems(typography::CAPTION))
                    .text_color(p.text.disabled)
                    .child(format!("{elapsed_secs}s")),
            );
        }
        if let Some(stop) = self.render_stop_button() {
            header = header.child(stop);
        }
        let mut row = v_flex()
            .w_full()
            .py(rems(space::XS))
            .gap(rems(space::XS))
            .child(header);
        if stage_shows_skeleton(self.stage.as_ref(), self.run_state.as_ref()) {
            row = row.child(render_thinking_skeleton(&p, reduce_motion));
        }
        let lifecycle_busy = matches!(
            self.run_state,
            Some(AiRunState::Cancelling | AiRunState::AwaitingSettlement)
        );
        if !lifecycle_busy && let Some(hint) = self.render_hint(elapsed_secs, &p) {
            row = row.child(hint);
        }
        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{SlowWaitHint, slow_wait_hint, stage_shows_skeleton};
    use transom_core::{AiRunStage, AiRunState};

    #[test]
    fn slow_wait_hints_follow_elapsed_thresholds_and_stage() {
        let waiting = AiRunStage::WaitingModel;
        assert_eq!(slow_wait_hint(Some(&waiting), 9), SlowWaitHint::None);
        assert_eq!(slow_wait_hint(Some(&waiting), 10), SlowWaitHint::Slow);
        assert_eq!(
            slow_wait_hint(Some(&waiting), 30),
            SlowWaitHint::StillWaiting
        );
        let starting = AiRunStage::StartingAcpAgent;
        assert_eq!(slow_wait_hint(Some(&starting), 30), SlowWaitHint::CheckAcp);
        let approval = AiRunStage::AwaitingApproval {
            summary: "写入配置".to_owned(),
        };
        assert_eq!(slow_wait_hint(Some(&approval), 60), SlowWaitHint::None);
    }

    #[test]
    fn skeleton_only_shows_before_first_token_or_tool() {
        assert!(stage_shows_skeleton(None, None));
        assert!(stage_shows_skeleton(
            Some(&AiRunStage::WaitingModel),
            Some(&AiRunState::Running)
        ));
        assert!(stage_shows_skeleton(
            Some(&AiRunStage::PreparingContext),
            Some(&AiRunState::Preparing)
        ));
        let generating = AiRunStage::GeneratingReply;
        assert!(!stage_shows_skeleton(Some(&generating), None));
        let approval = AiRunStage::AwaitingApproval {
            summary: "确认".to_owned(),
        };
        assert!(!stage_shows_skeleton(Some(&approval), None));
        assert!(!stage_shows_skeleton(
            Some(&AiRunStage::WaitingModel),
            Some(&AiRunState::Cancelling)
        ));
        assert!(!stage_shows_skeleton(
            Some(&AiRunStage::WaitingModel),
            Some(&AiRunState::AwaitingSettlement)
        ));
    }
}
