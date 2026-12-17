//! AI 运行生命周期状态机契约。
//!
//! 设计原理（Why）：
//! - 将“运行中 / 已完成 / 失败”的粗粒度隐式状态显式建模为可校验的状态机，区分
//!   已接收、准备、执行、等待结案、取消确认与终态，避免界面把模型输出结束误判为
//!   整轮完成；
//! - 状态迁移规则集中在核心契约层，由控制平面与界面共同复用，确保停止请求必须经过
//!   `Cancelling` 等待宿主确认后才能进入 `Interrupted`；
//! - 终态不可再迁移，非法迁移返回带当前/目标状态的强类型错误，调用方可记录告警而
//!   不会污染运行视图。

use thiserror::Error;

use super::ai_stage::AiRunStage;

/// 一次 AI 运行的粗粒度生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AiRunState {
    /// 请求已被控制平面接收并登记。
    Accepted,
    /// 正在准备会话上下文、启动或恢复外部 Agent。
    Preparing,
    /// 正在执行模型推理、文本输出、工具调用或等待审批。
    Running,
    /// 模型与工具循环已经结束，正在持久化会话条目与绑定并执行最终结算。
    AwaitingSettlement,
    /// 用户已请求停止，等待宿主确认收尾结果。
    Cancelling,
    /// 本次运行成功完成并完成结算。
    Completed,
    /// 本次运行因普通错误失败。
    Failed,
    /// 本次运行因达到轮次上限而暂停，可由用户继续。
    Paused,
    /// 本次运行因用户取消或中断而结束。
    Interrupted,
}

impl AiRunState {
    /// 是否为不可再迁移的终态。
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Paused | Self::Interrupted
        )
    }

    /// 是否仍属于活动运行。
    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }

    /// 判断当前状态是否允许迁移到目标状态。
    pub fn can_transition_to(self, next: Self) -> bool {
        if self == next || self.is_terminal() {
            return false;
        }
        if next.is_terminal() {
            return true;
        }
        matches!(
            (self, next),
            (
                Self::Accepted,
                Self::Preparing | Self::Running | Self::AwaitingSettlement | Self::Cancelling
            ) | (
                Self::Preparing,
                Self::Running | Self::AwaitingSettlement | Self::Cancelling
            ) | (Self::Running, Self::AwaitingSettlement | Self::Cancelling)
                | (Self::AwaitingSettlement, Self::Cancelling)
        )
    }

    /// 将细粒度活动阶段映射为粗粒度生命周期状态。
    pub fn from_stage(stage: &AiRunStage) -> Self {
        match stage {
            AiRunStage::PreparingContext
            | AiRunStage::StartingAcpAgent
            | AiRunStage::RestoringAcpSession => Self::Preparing,
            _ => Self::Running,
        }
    }

    /// 根据终态事件载荷推导终态。
    pub fn terminal_for(error: Option<&str>, cancelled: bool, paused: bool) -> Self {
        if cancelled {
            Self::Interrupted
        } else if paused {
            Self::Paused
        } else if error.is_some_and(|text| !text.trim().is_empty()) {
            Self::Failed
        } else {
            Self::Completed
        }
    }
}

/// 非法的运行状态迁移错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("非法 AI 运行状态迁移，当前状态: {from:?}，目标状态: {to:?}")]
pub struct AiRunStateTransitionError {
    pub from: AiRunState,
    pub to: AiRunState,
}

/// 可复用的运行生命周期状态机。
#[derive(Debug, Clone)]
pub struct AiRunStateMachine {
    current: AiRunState,
}

impl AiRunStateMachine {
    /// 以指定初始状态创建状态机。
    pub fn new(initial: AiRunState) -> Self {
        Self { current: initial }
    }

    /// 返回当前状态。
    pub fn current(&self) -> AiRunState {
        self.current
    }

    /// 尝试迁移到目标状态；目标与当前相同视为幂等成功且不产生变化。
    ///
    /// # Errors
    /// 当状态迁移违反生命周期规则时返回 [`AiRunStateTransitionError`]。
    pub fn transition(&mut self, next: AiRunState) -> Result<bool, AiRunStateTransitionError> {
        if next == self.current {
            return Ok(false);
        }
        if !self.current.can_transition_to(next) {
            return Err(AiRunStateTransitionError {
                from: self.current,
                to: next,
            });
        }
        self.current = next;
        Ok(true)
    }

    /// 根据活动阶段推进粗粒度状态；取消/结算/终态期间保持原状态。
    ///
    /// # Errors
    /// 当推导出的迁移非法时返回 [`AiRunStateTransitionError`]。
    pub fn apply_stage(
        &mut self,
        stage: &AiRunStage,
    ) -> Result<Option<AiRunState>, AiRunStateTransitionError> {
        if matches!(
            self.current,
            AiRunState::Cancelling | AiRunState::AwaitingSettlement
        ) || self.current.is_terminal()
        {
            return Ok(None);
        }
        let next = AiRunState::from_stage(stage);
        if next == self.current {
            return Ok(None);
        }
        self.transition(next)?;
        Ok(Some(next))
    }

    /// 在收到文本、工具或轮次事件时确保进入执行态。
    ///
    /// # Errors
    /// 当推导出的迁移非法时返回 [`AiRunStateTransitionError`]。
    pub fn mark_running(&mut self) -> Result<Option<AiRunState>, AiRunStateTransitionError> {
        if !matches!(self.current, AiRunState::Accepted | AiRunState::Preparing) {
            return Ok(None);
        }
        self.transition(AiRunState::Running)?;
        Ok(Some(AiRunState::Running))
    }

    /// 进入取消等待确认态。
    ///
    /// # Errors
    /// 当当前状态不允许进入取消态时返回 [`AiRunStateTransitionError`]。
    pub fn begin_cancel(&mut self) -> Result<bool, AiRunStateTransitionError> {
        self.transition(AiRunState::Cancelling)
    }

    /// 进入等待结算态；取消中或终态保持原状态。
    ///
    /// # Errors
    /// 当当前状态不允许进入结算态时返回 [`AiRunStateTransitionError`]。
    pub fn begin_settlement(&mut self) -> Result<bool, AiRunStateTransitionError> {
        if self.current == AiRunState::Cancelling || self.current.is_terminal() {
            return Ok(false);
        }
        self.transition(AiRunState::AwaitingSettlement)
    }

    /// 以终态结束运行。
    ///
    /// # Errors
    /// 当前状态无法迁移到推导终态时返回 [`AiRunStateTransitionError`]。
    pub fn finish(
        &mut self,
        error: Option<&str>,
        cancelled: bool,
        paused: bool,
    ) -> Result<AiRunState, AiRunStateTransitionError> {
        let terminal = AiRunState::terminal_for(error, cancelled, paused);
        self.transition(terminal)?;
        Ok(terminal)
    }
}

#[cfg(test)]
mod tests {
    use super::{AiRunState, AiRunStateMachine, AiRunStateTransitionError};
    use crate::commands::AiRunStage;

    #[test]
    fn lifecycle_enforces_settlement_and_terminal_immutability() {
        let mut machine = AiRunStateMachine::new(AiRunState::Accepted);
        assert_eq!(machine.current(), AiRunState::Accepted);
        assert!(
            machine
                .transition(AiRunState::Preparing)
                .expect("准备态迁移失败")
        );
        assert!(
            !machine
                .transition(AiRunState::Preparing)
                .expect("幂等迁移失败")
        );
        assert!(machine.mark_running().expect("进入执行态失败").is_some());
        assert!(machine.begin_settlement().expect("进入结算态失败"));
        assert_eq!(machine.current(), AiRunState::AwaitingSettlement);
        assert_eq!(
            machine.finish(None, false, false).expect("完成态失败"),
            AiRunState::Completed
        );
        assert_eq!(
            machine.transition(AiRunState::Running),
            Err(AiRunStateTransitionError {
                from: AiRunState::Completed,
                to: AiRunState::Running,
            })
        );
    }

    #[test]
    fn cancel_requires_cancelling_before_interrupted() {
        let mut machine = AiRunStateMachine::new(AiRunState::Running);
        assert!(machine.begin_cancel().expect("进入取消态失败"));
        assert!(!machine.begin_settlement().expect("取消中不应结算"));
        assert_eq!(machine.current(), AiRunState::Cancelling);
        assert!(
            machine
                .apply_stage(&AiRunStage::WaitingModel)
                .expect("取消后阶段应忽略")
                .is_none()
        );
        assert_eq!(
            machine.finish(None, true, false).expect("中断态失败"),
            AiRunState::Interrupted
        );
    }

    #[test]
    fn stage_mapping_distinguishes_preparing_and_running() {
        let mut machine = AiRunStateMachine::new(AiRunState::Accepted);
        let preparing = AiRunStage::StartingAcpAgent;
        assert_eq!(
            machine.apply_stage(&preparing).expect("准备阶段失败"),
            Some(AiRunState::Preparing)
        );
        let waiting = AiRunStage::WaitingModel;
        assert_eq!(
            machine.apply_stage(&waiting).expect("执行阶段失败"),
            Some(AiRunState::Running)
        );
        assert_eq!(
            AiRunState::terminal_for(Some("错误"), false, false),
            AiRunState::Failed
        );
        assert_eq!(
            AiRunState::terminal_for(Some("轮次上限"), false, true),
            AiRunState::Paused
        );
    }
}

#[cfg(test)]
#[test]
fn terminal_states_are_immutable_and_paused_can_continue_only_via_finish() {
    let mut machine = AiRunStateMachine::new(AiRunState::Accepted);
    assert!(machine.begin_cancel().expect("已接收应可取消"));
    assert_eq!(machine.current(), AiRunState::Cancelling);
    assert!(!machine.begin_settlement().expect("取消中不得进入结算"));
    assert_eq!(
        machine
            .finish(None, true, false)
            .expect("取消应进入中断终态"),
        AiRunState::Interrupted
    );
    assert!(machine.transition(AiRunState::Completed).is_err());

    let mut paused = AiRunStateMachine::new(AiRunState::Running);
    assert_eq!(
        paused
            .finish(Some("轮次上限"), false, true)
            .expect("应进入暂停终态"),
        AiRunState::Paused
    );
    assert!(paused.transition(AiRunState::Running).is_err());
}
