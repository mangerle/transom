//! ACP Agent 对应的本地 CLI 配置探测。
//!
//! 设计原理（Why）：Claude Code、Codex 与 Kimi 的本地配置路径和文件体积都由外部
//! 用户控制，必须在阻塞线程池读取并设置硬上限。单个候选文件读取或解析失败不会
//! 中断其他候选，而是累积为结构化告警交给上层 UI 展示。

use std::env;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use serde_json::Value;

use super::{AcpModelProbeResult, push_unique};

const MAX_LOCAL_ACP_CONFIG_BYTES: u64 = 256 * 1024;

/// 同步读取当前 Agent 的本地 CLI 配置；调用方负责放入阻塞线程池。
pub(super) fn read_local_cli_models(agent_id: &str) -> AcpModelProbeResult {
    let mut out = AcpModelProbeResult::default();
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);

    if agent_id.contains("claude") {
        read_claude_models(&mut out, home.as_deref());
    } else if agent_id.contains("codex") {
        read_codex_models(&mut out, home.as_deref());
    } else if let Some(var) = match agent_id {
        id if id.contains("kimi") => Some("KIMI_MODEL"),
        id if id.contains("opencode") => Some("OPENCODE_MODEL"),
        id if id.contains("pi") => Some("PI_MODEL"),
        _ => None,
    } && let Ok(model) = env::var(var)
        && !model.trim().is_empty()
    {
        out.current_model = Some(model.trim().to_owned());
        push_unique(&mut out.models, &model);
    }

    if !out.models.is_empty() || out.current_model.is_some() {
        out.source = super::AcpModelProbeSource::LocalConfig;
    }
    out
}

fn read_claude_models(out: &mut AcpModelProbeResult, home: Option<&Path>) {
    if let Ok(model) = env::var("ANTHROPIC_MODEL")
        && !model.trim().is_empty()
    {
        out.current_model = Some(model.trim().to_owned());
        push_unique(&mut out.models, &model);
    }
    let Some(home) = home else {
        out.warnings
            .push("未找到 HOME/USERPROFILE，无法探测 Claude 本地配置".to_owned());
        return;
    };
    for path in [
        home.join(".claude").join("settings.json"),
        home.join(".claude").join("settings.local.json"),
        home.join(".claude.json"),
    ] {
        match read_optional_bounded_utf8(&path) {
            Ok(Some(raw)) => match parse_claude_settings_json(&raw) {
                Ok(parsed) => merge_parsed(out, parsed),
                Err(reason) => out.warnings.push(format!(
                    "解析 Claude 配置失败，路径: {}，原因: {reason}",
                    path.display()
                )),
            },
            Ok(None) => {}
            Err(reason) => out.warnings.push(reason),
        }
    }
}

fn read_codex_models(out: &mut AcpModelProbeResult, home: Option<&Path>) {
    let Some(home) = home else {
        out.warnings
            .push("未找到 HOME/USERPROFILE，无法探测 Codex 本地配置".to_owned());
        return;
    };
    let path = home.join(".codex").join("config.toml");
    match read_optional_bounded_utf8(&path) {
        Ok(Some(raw)) => parse_codex_config_models(&raw, out),
        Ok(None) => {}
        Err(reason) => out.warnings.push(reason),
    }
}

/// 解析 Claude Code 本地 `~/.claude/settings.json` 中的模型配置。
pub(super) fn parse_claude_settings_json(raw: &str) -> Result<AcpModelProbeResult, String> {
    let value = serde_json::from_str::<Value>(raw).map_err(|err| err.to_string())?;
    let mut out = AcpModelProbeResult::default();
    if let Some(model) = value.get("model").and_then(Value::as_str) {
        let trimmed = model.trim();
        if !trimmed.is_empty() && trimmed != "default" {
            out.current_model = Some(trimmed.to_owned());
            push_unique(&mut out.models, trimmed);
        }
    }
    if let Some(env_obj) = value.get("env").and_then(Value::as_object) {
        for key in [
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
        ] {
            if let Some(model) = env_obj.get(key).and_then(Value::as_str) {
                let trimmed = model.trim();
                if !trimmed.is_empty() {
                    if key == "ANTHROPIC_MODEL" && out.current_model.is_none() {
                        out.current_model = Some(trimmed.to_owned());
                    }
                    push_unique(&mut out.models, trimmed);
                }
            }
        }
    }
    Ok(out)
}

fn parse_codex_config_models(raw: &str, out: &mut AcpModelProbeResult) {
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some((key, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "model" {
            continue;
        }
        let value = rhs.trim().trim_matches('"').trim_matches('\'').trim();
        if !value.is_empty() {
            out.current_model = Some(value.to_owned());
            push_unique(&mut out.models, value);
        }
    }
}

fn merge_parsed(out: &mut AcpModelProbeResult, parsed: AcpModelProbeResult) {
    if out.current_model.is_none() {
        out.current_model = parsed.current_model;
    }
    for model in parsed.models {
        push_unique(&mut out.models, &model);
    }
}

fn read_optional_bounded_utf8(path: &Path) -> Result<Option<String>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "读取本地 ACP 配置属性失败，路径: {}，原因: {err}",
                path.display()
            ));
        }
    };
    if metadata.len() > MAX_LOCAL_ACP_CONFIG_BYTES {
        return Err(format!(
            "本地 ACP 配置超过体积上限，路径: {}，实际: {} 字节，上限: {MAX_LOCAL_ACP_CONFIG_BYTES} 字节",
            path.display(),
            metadata.len()
        ));
    }
    let capacity = usize::try_from(metadata.len()).map_err(|err| {
        format!(
            "本地 ACP 配置尺寸无法转换，路径: {}，原因: {err}",
            path.display()
        )
    })?;
    let mut bytes = Vec::with_capacity(capacity);
    File::open(path)
        .and_then(|file| {
            file.take(MAX_LOCAL_ACP_CONFIG_BYTES.saturating_add(1))
                .read_to_end(&mut bytes)
        })
        .map_err(|err| {
            format!(
                "读取本地 ACP 配置失败，路径: {}，原因: {err}",
                path.display()
            )
        })?;
    if bytes.len() as u64 > MAX_LOCAL_ACP_CONFIG_BYTES {
        return Err(format!(
            "本地 ACP 配置读取期间超过体积上限，路径: {}，实际: {} 字节，上限: {MAX_LOCAL_ACP_CONFIG_BYTES} 字节",
            path.display(),
            bytes.len()
        ));
    }
    String::from_utf8(bytes).map(Some).map_err(|err| {
        format!(
            "本地 ACP 配置不是有效 UTF-8，路径: {}，原因: {err}",
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{
        AcpModelProbeResult, MAX_LOCAL_ACP_CONFIG_BYTES, parse_claude_settings_json,
        parse_codex_config_models, read_optional_bounded_utf8,
    };

    #[test]
    fn codex_parser_uses_exact_model_key() {
        let mut parsed = AcpModelProbeResult::default();
        parse_codex_config_models(
            "model = \"gpt-5.3-codex\"\nmodel_provider = \"openai\"\n",
            &mut parsed,
        );
        assert_eq!(parsed.current_model.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(parsed.models, vec!["gpt-5.3-codex".to_owned()]);
    }

    #[test]
    fn parses_claude_settings_custom_model() {
        let raw = r#"{
            "env": {
                "ANTHROPIC_MODEL": "deepseek-v4.1-flash",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL": "deepseek-v4.1-flash-eco"
            }
        }"#;
        let parsed = parse_claude_settings_json(raw).expect("解析 Claude 配置应成功");
        assert_eq!(parsed.current_model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(
            parsed.models,
            vec![
                "deepseek-v4.1-flash".to_owned(),
                "deepseek-v4.1-flash-eco".to_owned()
            ]
        );
    }

    #[test]
    fn malformed_claude_settings_is_reported() {
        assert!(parse_claude_settings_json("{not-json").is_err());
    }

    #[test]
    fn oversized_local_config_is_rejected() {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let path = dir.path().join("settings.json");
        let size = usize::try_from(MAX_LOCAL_ACP_CONFIG_BYTES + 1).expect("测试上限应可转换");
        std::fs::write(&path, vec![b' '; size]).expect("写入超限配置失败");
        let error = read_optional_bounded_utf8(&path).expect_err("超限配置必须失败");
        assert!(error.contains("体积上限"));
    }
}
