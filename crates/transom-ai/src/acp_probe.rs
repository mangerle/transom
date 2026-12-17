//! 外部 ACP Agent 真实模型探测：结合 ACP `session/new` 协议响应与本地 CLI 配置。

use std::env;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;
use transom_ai_contracts::acp::{
    AcpCapabilities, AcpConfigOption, is_acp_command_available, parse_acp_capabilities,
    parse_acp_config_options,
};

use crate::acp::configure_acp_process;
use crate::process_cleanup::terminate_child_and_reap;
use crate::protocol_lines::{MAX_PROTOCOL_LINE_BYTES, read_bounded_line};
use transom_ai_contracts::config::AcpAgentConfig;
use transom_ai_contracts::error::AiError;

mod local;

const ACP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 模型信息的实际来源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AcpModelProbeSource {
    /// 未取得任何有效来源。
    #[default]
    Unknown,
    /// 仅来自本地 CLI 配置。
    LocalConfig,
    /// 仅来自 ACP 协议响应。
    Acp,
    /// ACP 协议与本地 CLI 配置合并。
    Merged,
}

/// 外部 ACP Agent 模型探测结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpModelProbeResult {
    /// 当前默认/激活的模型 ID。
    pub current_model: Option<String>,
    /// 探测到的可用模型列表。
    pub models: Vec<String>,
    /// 会话响应返回的动态配置项（模型、推理等级等）。
    pub config_options: Vec<AcpConfigOption>,
    /// initialize 协商得到的 Agent 能力；ACP 协议探测失败时为 `None`。
    pub capabilities: Option<AcpCapabilities>,
    /// 模型信息主要来源。
    pub source: AcpModelProbeSource,
    /// 可恢复的本地配置或探测告警。
    pub warnings: Vec<String>,
    /// ACP 协议探测失败的完整原因；本地配置可用时仍保留该错误供 UI 展示。
    pub acp_error: Option<String>,
}

fn push_unique(list: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if !trimmed.is_empty() && !list.iter().any(|m| m == trimmed) {
        list.push(trimmed.to_owned());
    }
}

/// 从 ACP `session/new` 的 `result` 对象中提取当前模型与可用模型列表。
pub(crate) fn parse_session_new_models(result: &Value) -> AcpModelProbeResult {
    let mut out = AcpModelProbeResult {
        config_options: parse_acp_config_options(result),
        ..Default::default()
    };

    if let Some(models_obj) = result.get("models") {
        if let Some(cur) = models_obj
            .get("currentModelId")
            .or_else(|| models_obj.get("current_model_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.current_model = Some(cur.to_owned());
            push_unique(&mut out.models, cur);
        }
        if let Some(arr) = models_obj
            .get("availableModels")
            .or_else(|| models_obj.get("available_models"))
            .and_then(Value::as_array)
        {
            for item in arr {
                let id = item
                    .get("modelId")
                    .or_else(|| item.get("id"))
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .or_else(|| item.as_str());
                if let Some(m) = id {
                    push_unique(&mut out.models, m);
                }
            }
        }
    }

    if out.current_model.is_none()
        && let Some(m) = result.get("model").and_then(Value::as_str)
    {
        let trimmed = m.trim();
        if !trimmed.is_empty() {
            out.current_model = Some(trimmed.to_owned());
            push_unique(&mut out.models, trimmed);
        }
    }

    if let Some(opts) = result.get("configOptions").and_then(Value::as_array) {
        for opt in opts {
            if opt.get("category").and_then(Value::as_str) == Some("model") {
                if out.current_model.is_none()
                    && let Some(cur) = opt.get("currentValue").and_then(Value::as_str)
                {
                    let trimmed = cur.trim();
                    if !trimmed.is_empty() {
                        out.current_model = Some(trimmed.to_owned());
                    }
                }
                if let Some(choices) = opt.get("options").and_then(Value::as_array) {
                    for choice in choices {
                        if let Some(v) = choice
                            .get("value")
                            .or_else(|| choice.get("id"))
                            .and_then(Value::as_str)
                        {
                            push_unique(&mut out.models, v);
                        }
                    }
                }
            }
        }
    }

    out
}

async fn probe_via_acp_stdio(agent: &AcpAgentConfig) -> Result<AcpModelProbeResult, AiError> {
    let mut cmd = Command::new(&agent.command);
    cmd.args(&agent.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    configure_acp_process(&mut cmd, agent)?;

    let mut child = cmd.spawn().map_err(|err| AiError::AcpFailed {
        agent: agent.name.clone(),
        reason: format!("启动 ACP 探测进程失败: {err}"),
    })?;
    let mut stdin = child.stdin.take().ok_or_else(|| AiError::AcpFailed {
        agent: agent.name.clone(),
        reason: "无法获取 ACP 探测进程 stdin".to_owned(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| AiError::AcpFailed {
        agent: agent.name.clone(),
        reason: "无法获取 ACP 探测进程 stdout".to_owned(),
    })?;
    let mut reader = BufReader::new(stdout);

    let cwd = env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| ".".to_owned());

    let res = tokio::time::timeout(ACP_PROBE_TIMEOUT, async {
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "transom", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let init_line = format!("{init}\n");
        stdin
            .write_all(init_line.as_bytes())
            .await
            .map_err(|e| AiError::AcpFailed {
                agent: agent.name.clone(),
                reason: format!("写入 initialize 失败: {e}"),
            })?;
        stdin.flush().await.map_err(|e| AiError::AcpFailed {
            agent: agent.name.clone(),
            reason: format!("刷新 initialize 失败: {e}"),
        })?;

        let mut new_sent = false;
        let mut capabilities = None;
        while let Some(line) = read_bounded_line(&mut reader, MAX_PROTOCOL_LINE_BYTES)
            .await
            .map_err(|e| AiError::AcpFailed {
                agent: agent.name.clone(),
                reason: format!("读取 ACP 探测响应失败: {e}"),
            })?
        {
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let id = msg.get("id").and_then(Value::as_i64);
            if id == Some(1) && !new_sent {
                new_sent = true;
                capabilities = Some(parse_acp_capabilities(&msg));
                let req = json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "session/new",
                    "params": { "cwd": cwd, "mcpServers": [] }
                });
                let req_line = format!("{req}\n");
                stdin
                    .write_all(req_line.as_bytes())
                    .await
                    .map_err(|e| AiError::AcpFailed {
                        agent: agent.name.clone(),
                        reason: format!("写入 session/new 失败: {e}"),
                    })?;
                stdin.flush().await.map_err(|e| AiError::AcpFailed {
                    agent: agent.name.clone(),
                    reason: format!("刷新 session/new 失败: {e}"),
                })?;
            } else if id == Some(2) {
                if let Some(err) = msg.get("error") {
                    return Err(AiError::AcpFailed {
                        agent: agent.name.clone(),
                        reason: format!("ACP session/new 返回错误: {err}"),
                    });
                }
                if let Some(result) = msg.get("result") {
                    let mut out = parse_session_new_models(result);
                    out.capabilities = capabilities;
                    return Ok(out);
                }
                return Ok(AcpModelProbeResult {
                    capabilities,
                    ..Default::default()
                });
            }
        }
        Ok(AcpModelProbeResult::default())
    })
    .await;

    drop(stdin);
    terminate_child_and_reap(&mut child, &format!("ACP 模型探测 {}", agent.name)).await;

    match res {
        Ok(inner) => inner,
        Err(_) => Err(AiError::AcpFailed {
            agent: agent.name.clone(),
            reason: "ACP 模型探测超时".to_owned(),
        }),
    }
}

/// 探测外部 ACP Agent 的实际可用模型与当前默认模型。
///
/// # Errors
/// 当外部命令不存在且本地 CLI 配置中也未发现有效模型配置时返回 [`AiError`]。
pub async fn probe_acp_models(agent: &AcpAgentConfig) -> Result<AcpModelProbeResult, AiError> {
    let agent_id = agent.id.clone();
    let command = agent.command.clone();
    let (local, command_available) = tokio::task::spawn_blocking(move || {
        (
            local::read_local_cli_models(&agent_id),
            is_acp_command_available(&command),
        )
    })
    .await
    .map_err(|err| AiError::AcpFailed {
        agent: agent.name.clone(),
        reason: format!("本地 ACP 配置探测任务异常结束: {err}"),
    })?;
    let local_has_models = !local.models.is_empty() || local.current_model.is_some();

    let mut acp_result = None;
    let mut acp_error = None;
    if command_available {
        match probe_via_acp_stdio(agent).await {
            Ok(result) => acp_result = Some(result),
            Err(err) => acp_error = Some(err.to_string()),
        }
    } else {
        acp_error = Some(format!("未找到可用的 ACP 命令: {}", agent.command));
    }
    let acp_has_models = acp_result
        .as_ref()
        .is_some_and(|result| !result.models.is_empty() || result.current_model.is_some());

    let mut merged = acp_result.unwrap_or_default();
    for model in local.models {
        push_unique(&mut merged.models, &model);
    }
    if merged
        .current_model
        .as_deref()
        .is_none_or(|current| current.is_empty() || current == "default")
        && let Some(local_current) = local.current_model
    {
        merged.current_model = Some(local_current);
    }
    merged.source = match (acp_has_models, local_has_models) {
        (true, true) => AcpModelProbeSource::Merged,
        (true, false) => AcpModelProbeSource::Acp,
        (false, true) => AcpModelProbeSource::LocalConfig,
        (false, false) => AcpModelProbeSource::Unknown,
    };
    merged.warnings.extend(local.warnings);
    if let Some(error) = &acp_error {
        merged.warnings.push(format!("ACP 协议探测失败: {error}"));
    }
    merged.acp_error = acp_error;
    if merged.models.is_empty() && merged.current_model.is_none() && merged.warnings.is_empty() {
        merged
            .warnings
            .push("未能从 ACP 或本地配置获取到可用模型".to_owned());
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_session_new_models_and_config_options() {
        let payload = json!({
            "sessionId": "sess-1",
            "models": {
                "currentModelId": "deepseek-v4.1-flash",
                "availableModels": [
                    { "modelId": "deepseek-v4.1-flash", "name": "DeepSeek V4.1 Flash" },
                    { "modelId": "deepseek-v4.1-flash-eco", "name": "Eco" }
                ]
            }
        });
        let parsed = parse_session_new_models(&payload);
        assert_eq!(parsed.current_model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(
            parsed.models,
            vec![
                "deepseek-v4.1-flash".to_owned(),
                "deepseek-v4.1-flash-eco".to_owned()
            ]
        );

        let fallback = json!({
            "configOptions": [{
                "category": "model",
                "currentValue": "gpt-5.3-codex",
                "options": [
                    { "value": "gpt-5.3-codex" },
                    { "value": "o4-mini" }
                ]
            }]
        });
        let parsed_fallback = parse_session_new_models(&fallback);
        assert_eq!(
            parsed_fallback.current_model.as_deref(),
            Some("gpt-5.3-codex")
        );
        assert_eq!(
            parsed_fallback.models,
            vec!["gpt-5.3-codex".to_owned(), "o4-mini".to_owned()]
        );
        assert_eq!(parsed_fallback.config_options.len(), 1);
        assert_eq!(parsed_fallback.config_options[0].category, "model");
    }
}
