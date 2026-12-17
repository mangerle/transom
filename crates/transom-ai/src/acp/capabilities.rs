//! ACP 能力协商与动态配置项应用辅助。

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};

use transom_ai_contracts::acp::AcpConfigOption;
use transom_ai_contracts::error::AiError;

use super::AcpRunInput;
use super::session::RpcIdSeq;
use crate::acp_parse::{format_acp_rpc_error, write_json_line};

const CONFIG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 构造 ACP `session/prompt` 的结构化多模态内容块。
///
/// 设计原理（Why）：ACP 将图片作为独立 `image` 内容块而非拼入文本；当 Agent 未在
/// `initialize` 中声明 `promptCapabilities.image` 时明确拒绝，避免静默丢弃用户图片。
pub(super) fn build_prompt_blocks(
    prompt: &str,
    images: &[(String, String)],
    supports_images: bool,
    agent_name: &str,
) -> Result<Vec<Value>, AiError> {
    if !images.is_empty() && !supports_images {
        return Err(AiError::AcpFailed {
            agent: agent_name.to_owned(),
            reason: "当前 ACP Agent 未声明图片输入能力，无法发送图片附件".to_owned(),
        });
    }
    let mut blocks = Vec::with_capacity(images.len().saturating_add(1));
    if !prompt.is_empty() || images.is_empty() {
        blocks.push(json!({ "type": "text", "text": prompt }));
    }
    for (media_type, data) in images {
        blocks.push(json!({
            "type": "image",
            "mimeType": media_type,
            "data": data
        }));
    }
    Ok(blocks)
}

/// 按类别或 ID 提示查找 ACP 动态配置项。
pub(super) fn find_config_option<'a>(
    options: &'a [AcpConfigOption],
    categories: &[&str],
    id_keywords: &[&str],
) -> Option<&'a AcpConfigOption> {
    options
        .iter()
        .find(|option| option.matches_hints(categories, id_keywords))
}

fn validate_option_value(
    option: &AcpConfigOption,
    value: &str,
    agent_name: &str,
) -> Result<(), AiError> {
    if option.options.is_empty() || option.accepts_value(value) {
        return Ok(());
    }
    let allowed = option
        .options
        .iter()
        .map(|item| item.value.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Err(AiError::AcpFailed {
        agent: agent_name.to_owned(),
        reason: format!(
            "配置项 `{}` 的值 `{value}` 不在协商返回的可选项中（可选: {allowed}）",
            option.id
        ),
    })
}

async fn set_config_option(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
    session_id: &str,
    option: &AcpConfigOption,
    value: &str,
) -> Result<(), AiError> {
    let server_name = &input.agent.name;
    validate_option_value(option, value, server_name)?;
    let request_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/set_config_option",
            "params": {
                "sessionId": session_id,
                "configId": option.id,
                "value": value
            }
        }),
        server_name,
    )
    .await?;
    let response = crate::acp_parse::wait_response_raw(
        reader,
        request_id,
        CONFIG_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    if let Some(error) = response.get("error") {
        return Err(AiError::AcpFailed {
            agent: server_name.clone(),
            reason: format!(
                "设置 ACP 配置项 `{}` 为 `{value}` 失败: {}",
                option.id,
                format_acp_rpc_error(error, false)
            ),
        });
    }
    Ok(())
}

async fn set_legacy_model(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
    session_id: &str,
    model_id: &str,
) -> Result<(), AiError> {
    let server_name = &input.agent.name;
    let request_id = id_seq.next();
    write_json_line(
        stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "session/set_model",
            "params": { "sessionId": session_id, "modelId": model_id }
        }),
        server_name,
    )
    .await?;
    let response = crate::acp_parse::wait_response_raw(
        reader,
        request_id,
        CONFIG_TIMEOUT,
        &input.cancel,
        server_name,
    )
    .await?;
    let Some(error) = response.get("error") else {
        return Ok(());
    };
    if error.get("code").and_then(Value::as_i64) == Some(-32601) {
        log::warn!(
            "ACP Agent（{server_name}）不支持 session/set_model，将沿用默认模型: {}",
            format_acp_rpc_error(error, false)
        );
        return Ok(());
    }
    Err(AiError::AcpFailed {
        agent: server_name.clone(),
        reason: format!(
            "切换 ACP 模型（{model_id}）失败: {}",
            format_acp_rpc_error(error, false)
        ),
    })
}

/// 在会话建立/恢复后应用模型与推理等级配置：优先使用协商出的 configOptions。
pub(super) async fn apply_session_config(
    input: &AcpRunInput,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    id_seq: &mut RpcIdSeq,
    session_id: &str,
    config_options: &[AcpConfigOption],
) -> Result<(), AiError> {
    let model = input
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(model_id) = model {
        if let Some(option) = find_config_option(config_options, &["model"], &["model"]) {
            set_config_option(input, stdin, reader, id_seq, session_id, option, model_id).await?;
        } else {
            set_legacy_model(input, stdin, reader, id_seq, session_id, model_id).await?;
        }
    }
    let effort = input
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(effort_value) = effort {
        if let Some(option) = find_config_option(
            config_options,
            &["thought_level", "reasoning_effort"],
            &["thought", "reason"],
        ) {
            set_config_option(
                input,
                stdin,
                reader,
                id_seq,
                session_id,
                option,
                effort_value,
            )
            .await?;
        } else {
            log::warn!(
                "ACP Agent（{}）未声明推理等级配置项，忽略本轮推理等级选择: {effort_value}",
                input.agent.name
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{build_prompt_blocks, find_config_option, validate_option_value};
    use transom_ai_contracts::acp::{AcpConfigOption, AcpSelectOption};

    #[test]
    fn builds_structured_content_blocks_and_rejects_unsupported_images() {
        let blocks = build_prompt_blocks(
            "检查截图",
            &[("image/png".to_owned(), "AAAA".to_owned())],
            true,
            "测试 Agent",
        )
        .expect("应构造多模态内容块");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        let error = build_prompt_blocks(
            "检查截图",
            &[("image/png".to_owned(), "AAAA".to_owned())],
            false,
            "测试 Agent",
        )
        .expect_err("未声明图片能力必须拒绝");
        assert!(error.to_string().contains("图片输入能力"));
    }

    #[test]
    fn finds_dynamic_thought_level_option() {
        let options = vec![
            AcpConfigOption {
                id: "model".to_owned(),
                category: "model".to_owned(),
                options: vec![AcpSelectOption {
                    value: "gpt".to_owned(),
                    label: "GPT".to_owned(),
                }],
                ..Default::default()
            },
            AcpConfigOption {
                id: "reasoning".to_owned(),
                category: "thought_level".to_owned(),
                ..Default::default()
            },
        ];
        assert_eq!(
            find_config_option(&options, &["thought_level"], &["reason"]).map(|o| o.id.as_str()),
            Some("reasoning")
        );
        let error = validate_option_value(&options[0], "unknown", "测试 Agent")
            .expect_err("不在协商选项内必须拒绝");
        assert!(error.to_string().contains("不在协商返回的可选项中"));
        validate_option_value(&options[0], "gpt", "测试 Agent").expect("合法选项应通过");
    }
}
