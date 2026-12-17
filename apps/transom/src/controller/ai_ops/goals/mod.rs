//! 会话长期目标（Goal）的控制平面服务、命令处理与预算守护任务。

mod commands;
mod service;
mod state;
mod watchdog;

pub(in crate::controller) use commands::{handle_goal_command, purge_conversation_goal};
pub(in crate::controller) use service::AiGoalService;
pub(in crate::controller) use state::{BeginRunOutcome, now_epoch_ms};
pub(in crate::controller) use watchdog::{spawn_goal_watchdog, stop_goal_watchdog};
