//! AI 面板右侧抽屉与设置表单子域（模型配置、历史、记忆、技能与策略钩子）。

pub(in crate::app::ai) mod acp_actions;
pub(in crate::app::ai) mod config_drawer;
pub(in crate::app::ai) mod config_drawer_general;
pub(in crate::app::ai) mod config_form;
pub(in crate::app::ai) mod goal_drawer;
pub(in crate::app::ai) mod goal_form;
pub(in crate::app::ai) mod history_drawer;
pub(in crate::app::ai) mod memory_drawer;
pub(in crate::app::ai) mod model_picker;
pub(in crate::app::ai) mod model_table;
pub(in crate::app::ai) mod policy_hooks_actions;
pub(in crate::app::ai) mod policy_hooks_drawer;
pub(in crate::app::ai) mod resources_drawer;
mod resources_rows;
pub(in crate::app::ai) mod settings_actions;
pub(in crate::app::ai) mod skills_drawer;
pub(in crate::app::ai) mod skills_drawer_render;
