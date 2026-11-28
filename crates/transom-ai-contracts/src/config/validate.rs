//! AI 配置的跨字段不变量与运行时边界校验。
//!
//! 设计原理（Why）：配置校验同时涉及供应商、模型、ACP Agent 与运行限制，
//! 集中到独立模块可让配置 DTO 保持声明式，避免单个契约文件同时承担数据结构、
//! 模型解析和跨领域校验。校验只返回强类型 [`AiError::InvalidConfig`]，不读写
//! 外部系统，也不记录日志。

use std::collections::HashSet;

use super::{
    AiSettings, MAX_COMMAND_TIMEOUT_SECS, MAX_CONTEXT_WINDOW, MAX_MAX_TURNS,
    MAX_MODEL_OUTPUT_TOKENS, MIN_COMMAND_TIMEOUT_SECS, MIN_MAX_TURNS,
};
use crate::error::AiError;

impl AiSettings {
    /// 校验配置的跨字段不变量与运行时边界。
    ///
    /// # Errors
    /// 供应商/模型标识重复、默认模型不存在、ACP 引用失效或数值参数越界时返回
    /// [`AiError::InvalidConfig`]。
    pub fn validate(&self) -> Result<(), AiError> {
        self.validate_runtime_limits()?;
        self.validate_providers_and_models()?;
        self.validate_default_model()?;
        self.validate_acp_agents()
    }

    fn validate_runtime_limits(&self) -> Result<(), AiError> {
        if !(MIN_MAX_TURNS..=MAX_MAX_TURNS).contains(&self.max_turns) {
            return Err(invalid_config(
                "max_turns",
                format!(
                    "必须在 {MIN_MAX_TURNS}..={MAX_MAX_TURNS} 范围内，当前为 {}",
                    self.max_turns
                ),
            ));
        }
        if !(MIN_COMMAND_TIMEOUT_SECS..=MAX_COMMAND_TIMEOUT_SECS)
            .contains(&self.command_timeout_secs)
        {
            return Err(invalid_config(
                "command_timeout_secs",
                format!(
                    "必须在 {MIN_COMMAND_TIMEOUT_SECS}..={MAX_COMMAND_TIMEOUT_SECS} 秒范围内，当前为 {}",
                    self.command_timeout_secs
                ),
            ));
        }
        if !matches!(self.response_language.as_str(), "zh" | "en") {
            return Err(invalid_config(
                "response_language",
                format!("仅支持 zh 或 en，当前为 `{}`", self.response_language),
            ));
        }
        Ok(())
    }

    fn validate_providers_and_models(&self) -> Result<(), AiError> {
        let model_count = self
            .providers
            .iter()
            .map(|provider| provider.models.len())
            .sum();
        let mut provider_ids = HashSet::with_capacity(self.providers.len());
        let mut model_ids = HashSet::with_capacity(model_count);
        for provider in &self.providers {
            let provider_id = provider.id.trim();
            if provider_id.is_empty() {
                return Err(invalid_config("provider.id", "供应商 ID 不能为空"));
            }
            if !provider_ids.insert(provider_id) {
                return Err(invalid_config(
                    "provider.id",
                    format!("供应商标识重复: {provider_id}"),
                ));
            }
            if provider_id != provider.id {
                return Err(invalid_config(
                    "provider.id",
                    format!("供应商 ID 不得包含首尾空白: `{}`", provider.id),
                ));
            }
            let mut model_names = HashSet::with_capacity(provider.models.len());
            for model in &provider.models {
                if model.id.trim().is_empty() {
                    return Err(invalid_config(
                        "model.id",
                        format!("供应商 {provider_id} 中存在空模型 ID"),
                    ));
                }
                if model.id.trim() != model.id {
                    return Err(invalid_config(
                        "model.id",
                        format!("模型 ID 不得包含首尾空白: `{}`", model.id),
                    ));
                }
                if !model_ids.insert(model.id.as_str()) {
                    return Err(invalid_config(
                        "model.id",
                        format!("模型标识重复: {}", model.id),
                    ));
                }
                if model.name.trim().is_empty() {
                    return Err(invalid_config(
                        "model.name",
                        format!("模型 {} 的请求名称不能为空", model.id),
                    ));
                }
                if model.name.trim() != model.name {
                    return Err(invalid_config(
                        "model.name",
                        format!("模型 {} 的请求名称不得包含首尾空白", model.id),
                    ));
                }
                if !model_names.insert(model.name.as_str()) {
                    return Err(invalid_config(
                        "model.name",
                        format!("供应商 {provider_id} 中模型请求名称重复: {}", model.name),
                    ));
                }
                if let Some(context_window) = model.context_window
                    && (context_window == 0 || context_window > MAX_CONTEXT_WINDOW)
                {
                    return Err(invalid_config(
                        "model.context_window",
                        format!(
                            "模型 {} 的上下文窗口必须在 1..={MAX_CONTEXT_WINDOW} 范围内，当前为 {context_window}",
                            model.id
                        ),
                    ));
                }
                if let Some(max_tokens) = model.max_tokens
                    && !(1..=MAX_MODEL_OUTPUT_TOKENS).contains(&max_tokens)
                {
                    return Err(invalid_config(
                        "model.max_tokens",
                        format!(
                            "模型 {} 的最大输出必须在 1..={MAX_MODEL_OUTPUT_TOKENS} 范围内，当前为 {max_tokens}",
                            model.id
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_default_model(&self) -> Result<(), AiError> {
        if !self.default_model.trim().is_empty() && self.find_model(&self.default_model).is_none() {
            return Err(invalid_config(
                "default_model",
                format!("默认模型 `{}` 不存在", self.default_model),
            ));
        }
        if self
            .providers
            .iter()
            .any(|provider| !provider.models.is_empty())
            && self.default_model.trim().is_empty()
        {
            return Err(invalid_config(
                "default_model",
                "存在可用模型时必须明确指定默认模型",
            ));
        }
        Ok(())
    }

    fn validate_acp_agents(&self) -> Result<(), AiError> {
        let mut acp_ids = HashSet::with_capacity(self.acp_agents.len());
        for agent in &self.acp_agents {
            if agent.id.trim().is_empty() {
                return Err(invalid_config("acp_agent.id", "ACP Agent ID 不能为空"));
            }
            if !acp_ids.insert(agent.id.as_str()) {
                return Err(invalid_config(
                    "acp_agent.id",
                    format!("ACP Agent 标识重复: {}", agent.id),
                ));
            }
            if agent.enabled && agent.command.trim().is_empty() {
                return Err(invalid_config(
                    "acp_agent.command",
                    format!("启用中的 ACP Agent {} 缺少启动命令", agent.id),
                ));
            }
        }
        if let Some(active) = self.active_acp_agent_id.as_deref()
            && !self
                .acp_agents
                .iter()
                .any(|agent| agent.id == active && agent.enabled)
        {
            return Err(invalid_config(
                "active_acp_agent_id",
                format!("活动 ACP Agent `{active}` 不存在或未启用"),
            ));
        }
        Ok(())
    }
}

fn invalid_config(field: impl Into<String>, reason: impl Into<String>) -> AiError {
    AiError::InvalidConfig {
        field: field.into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AiSettings, ModelConfig, ProviderConfig};

    fn settings_with_model(model_id: &str) -> AiSettings {
        AiSettings {
            providers: vec![ProviderConfig {
                id: "provider-1".to_owned(),
                name: "测试供应商".to_owned(),
                models: vec![ModelConfig {
                    id: model_id.to_owned(),
                    name: model_id.to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            default_model: model_id.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn rejects_duplicates_and_invalid_defaults() {
        let mut duplicate_provider = settings_with_model("model-a");
        duplicate_provider
            .providers
            .push(duplicate_provider.providers[0].clone());
        assert!(duplicate_provider.validate().is_err());

        let mut duplicate_model = settings_with_model("model-a");
        duplicate_model.providers[0].models.push(ModelConfig {
            id: "model-a".to_owned(),
            name: "model-b".to_owned(),
            ..Default::default()
        });
        assert!(duplicate_model.validate().is_err());

        let mut missing_default = settings_with_model("model-a");
        missing_default.default_model = "missing".to_owned();
        assert!(missing_default.validate().is_err());
    }

    #[test]
    fn rejects_out_of_range_runtime_limits() {
        let mut settings = settings_with_model("model-a");
        settings.max_turns = 0;
        assert!(settings.validate().is_err());

        settings.max_turns = 10;
        settings.command_timeout_secs = 1;
        assert!(settings.validate().is_err());

        settings.command_timeout_secs = 60;
        settings.providers[0].models[0].context_window = Some(0);
        assert!(settings.validate().is_err());
    }
}
