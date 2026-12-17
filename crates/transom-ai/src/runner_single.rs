//! 单轮无工具轻量模型调用（终端内联命令生成、上下文压缩摘要），支持超时与取消令牌。

use std::sync::Arc;

use futures::StreamExt as _;
use parking_lot::Mutex;
use rig_agent::agent::{
    AgentBuilder, AgentHook, HookContext, ModelTurnAction, ModelTurnFinished, MultiTurnStreamItem,
};
use rig_core::catalog::ModelSpec;
use rig_core::message::{AssistantContent, Message};
use rig_core::providers::registry::ProviderId;
use tokio_util::sync::CancellationToken;

use crate::runner::build_dyn_model;
use transom_ai_contracts::config::ModelTarget;
use transom_ai_contracts::error::AiError;

/// 单轮无工具文本生成请求参数。
struct SingleTurnRequest<'a> {
    target: &'a ModelTarget,
    preamble: &'a str,
    prompt: &'a str,
    timeout_secs: u64,
    operation: &'a str,
    cancel: &'a CancellationToken,
    /// 摘要等场景可由 rig-memory `fit_to_model` 推导输出上限。
    max_tokens: Option<u64>,
}

async fn run_single_turn_text(request: SingleTurnRequest<'_>) -> Result<String, AiError> {
    let SingleTurnRequest {
        target,
        preamble,
        prompt,
        timeout_secs,
        operation,
        cancel,
        max_tokens,
    } = request;
    struct TextCollector(Arc<Mutex<String>>);
    impl AgentHook for TextCollector {
        async fn on_model_turn_finished(
            &self,
            _ctx: &HookContext,
            event: ModelTurnFinished<'_>,
        ) -> ModelTurnAction {
            let mut buf = self.0.lock();
            for item in event.content {
                if let AssistantContent::Text(t) = item {
                    buf.push_str(&t.text);
                }
            }
            ModelTurnAction::continue_run()
        }
    }

    if cancel.is_cancelled() {
        return Err(AiError::Cancelled);
    }

    let model = build_dyn_model(target);
    let collected = Arc::new(Mutex::new(String::new()));
    let mut builder = AgentBuilder::new(model)
        .preamble(preamble)
        .add_hook(TextCollector(collected.clone()));
    if let Some(max_tokens) = max_tokens {
        builder = builder.max_tokens(max_tokens);
    }
    let agent = builder.build();
    let fut = async {
        let mut stream = agent.prompt(Message::user(prompt.to_owned())).stream();
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AiError::Cancelled),
                item = stream.next() => item,
            };
            let Some(item) = next else {
                break;
            };
            match item {
                Ok(MultiTurnStreamItem::FinalResponse(_)) => break,
                Ok(_) => {}
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(AiError::Cancelled);
                    }
                    return Err(AiError::ModelCallFailed {
                        protocol: target.protocol.as_str().to_owned(),
                        model: target.model.clone(),
                        reason: err.to_string(),
                    });
                }
            }
        }
        Ok(collected.lock().clone())
    };
    tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), fut)
        .await
        .map_err(|_| AiError::Timeout {
            operation: operation.to_owned(),
            timeout_secs,
        })?
}

/// 单轮无工具轻量生成终端内联命令（Ctrl/Cmd+I），带 20 秒超时与可取消支持。
///
/// # Errors
/// 模型调用失败、20 秒超时或取消时返回 [`AiError`]。
pub async fn generate_inline_command_with_cancel(
    target: &ModelTarget,
    prompt: &str,
    host_label: &str,
    platform: &str,
    cancel: &CancellationToken,
) -> Result<String, AiError> {
    let preamble = format!(
        "你是终端命令行助手。目标主机: {host_label}，平台: {platform}。\n\
        请把用户的自然语言需求转换为一条可直接执行的单行 Shell 命令。\n\
        必须严格只输出如下 JSON（不要 markdown 代码块，不要多余文字）：\n\
        {{\"command\":\"...\",\"explanation\":\"一句话中文解释\"}}"
    );
    run_single_turn_text(SingleTurnRequest {
        target,
        preamble: &preamble,
        prompt,
        timeout_secs: 20,
        operation: "内联命令生成",
        cancel,
        max_tokens: None,
    })
    .await
}

/// 单轮无工具轻量生成终端内联命令（默认无外部取消令牌的兼容入口）。
///
/// # Errors
/// 模型调用失败或 20 秒超时时返回 [`AiError`]。
pub async fn generate_inline_command(
    target: &ModelTarget,
    prompt: &str,
    host_label: &str,
    platform: &str,
) -> Result<String, AiError> {
    generate_inline_command_with_cancel(
        target,
        prompt,
        host_label,
        platform,
        &CancellationToken::new(),
    )
    .await
}

const COMPACTION_SUMMARY_PREAMBLE: &str = "你是运维对话上下文压缩器。请阅读用户与助手的历史对话，输出供另一个大模型继续工作的结构化上下文检查点。\n不要继续对话，不要回答对话中的问题，只输出结构化摘要正文，不要寒暄。";

const COMPACTION_SUMMARY_TEMPLATE: &str = "请按以下 Markdown 结构输出完整摘要：\n\n## 目标\n[用户希望完成什么；若包含多个任务请分别列出]\n\n## 约束与偏好\n- [用户提出的约束、偏好或要求；无则填“无”]\n\n## 进展\n### 已完成\n- [x] [已完成的任务/变更]\n\n### 进行中\n- [ ] [当前工作]\n\n### 阻塞\n- [阻碍进展的问题；无则填“无”]\n\n## 关键决策\n- **[决策]**：[简要原因]\n\n## 下一步\n1. [接下来应执行的有序步骤]\n\n## 关键上下文\n- [继续工作所需的数据、示例或引用；无则填“无”]\n\n要求：每节保持简洁；必须保留精确的文件路径、命令、函数名、主机、端口、配置项和错误信息。";

const COMPACTION_UPDATE_TEMPLATE: &str = "以上 <conversation> 是新增对话，请合并进 <previous-summary> 中的已有摘要并输出更新后的完整摘要。规则：\n- 保留已有摘要中的全部有效信息，补充新增进展、决策与关键上下文；\n- 更新进展（已完成/进行中/阻塞）与下一步，已完成事项移入“已完成”，已解决的阻塞可移除；\n- 保留精确的文件路径、命令、函数名、主机、端口、配置项和错误信息；\n- 已不再相关的内容可以删除；\n- 继续使用与已有摘要相同的章节结构。";

fn build_compaction_prompt(
    transcript: &str,
    focus: &str,
    previous_summary: Option<&str>,
) -> String {
    let previous = previous_summary
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let mut prompt = String::with_capacity(transcript.len() + 1024);
    prompt.push_str("<conversation>\n");
    prompt.push_str(transcript.trim());
    prompt.push_str("\n</conversation>\n\n");
    if let Some(previous) = previous {
        prompt.push_str("<previous-summary>\n");
        prompt.push_str(previous);
        prompt.push_str("\n</previous-summary>\n\n");
        prompt.push_str(COMPACTION_UPDATE_TEMPLATE);
    } else {
        prompt.push_str(COMPACTION_SUMMARY_TEMPLATE);
    }
    let focus = focus.trim();
    if !focus.is_empty() {
        prompt.push_str("\n\n用户额外要求重点保留以下内容：");
        prompt.push_str(focus);
    }
    prompt
}

/// 依据目标模型窗口构造摘要用 `ModelSpec`，复用 rig-memory 的 `fit_to_model` 规则。
fn summary_model_spec(target: &ModelTarget) -> Option<ModelSpec> {
    let provider = ProviderId::catalog("openai").or_else(|| ProviderId::catalog("anthropic"))?;
    let mut spec = ModelSpec::new(provider, target.model.clone());
    if target.context_window > 0 {
        spec = spec.with_context_window(target.context_window);
    }
    if let Some(max_tokens) = target.request_max_tokens() {
        spec = spec.with_max_output_tokens(u32::try_from(max_tokens).unwrap_or(u32::MAX));
    }
    Some(spec)
}

/// 调用当前模型生成保留指定重点的上下文压缩摘要（`/compact`），支持取消令牌。
///
/// 设计原理（Why）：复用 rig-memory 的会话序列化、增量摘要模板与 `fit_to_model`
/// 窗口拟合能力；有历史压缩摘要时以 `<previous-summary>` 做增量更新，避免重复压缩丢失早期信息。
///
/// # Errors
/// 模型调用失败、返回空摘要、25 秒超时或取消时返回 [`AiError`]。
pub async fn summarize_for_compaction_with_cancel(
    target: &ModelTarget,
    transcript: &str,
    focus: &str,
    previous_summary: Option<&str>,
    cancel: &CancellationToken,
) -> Result<String, AiError> {
    let (fitted_transcript, max_tokens) = match summary_model_spec(target) {
        Some(spec) => {
            let (text, max_tokens) = rig_memory::fit_to_model(transcript, &spec, 4096);
            (text, max_tokens)
        }
        None => (std::borrow::Cow::Borrowed(transcript), None),
    };
    let prompt = build_compaction_prompt(&fitted_transcript, focus, previous_summary);
    let raw = run_single_turn_text(SingleTurnRequest {
        target,
        preamble: COMPACTION_SUMMARY_PREAMBLE,
        prompt: &prompt,
        timeout_secs: 25,
        operation: "上下文压缩摘要",
        cancel,
        max_tokens,
    })
    .await?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AiError::ModelCallFailed {
            protocol: target.protocol.as_str().to_owned(),
            model: target.model.clone(),
            reason: "模型返回空摘要".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

/// 调用当前模型生成保留指定重点的上下文压缩摘要（兼容入口）。
///
/// # Errors
/// 模型调用失败、返回空摘要或 25 秒超时时返回 [`AiError`]。
pub async fn summarize_for_compaction(
    target: &ModelTarget,
    transcript: &str,
    focus: &str,
    previous_summary: Option<&str>,
) -> Result<String, AiError> {
    summarize_for_compaction_with_cancel(
        target,
        transcript,
        focus,
        previous_summary,
        &CancellationToken::new(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::{build_compaction_prompt, generate_inline_command_with_cancel, summary_model_spec};
    use transom_ai_contracts::config::{ModelTarget, ProviderProtocol};
    use transom_ai_contracts::error::AiError;
    use transom_ai_contracts::thinking::{ThinkingEffort, ThinkingSwitch};

    #[tokio::test]
    async fn pre_cancelled_single_turn_returns_cancelled_immediately() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let target = ModelTarget {
            protocol: ProviderProtocol::OpenAi,
            base_url: "http://127.0.0.1:1".to_owned(),
            api_key: String::new(),
            model: "test-model".to_owned(),
            vision: false,
            effort: Some(ThinkingEffort::Low),
            thinking_switch: ThinkingSwitch::default(),
            max_tokens: None,
            context_window: 8192,
        };
        let err = generate_inline_command_with_cancel(&target, "ls", "local", "linux", &cancel)
            .await
            .expect_err("已取消令牌必须立即返回 Cancelled");
        assert!(matches!(err, AiError::Cancelled));
    }

    #[test]
    fn compaction_prompt_uses_structured_initial_and_incremental_templates() {
        let initial = build_compaction_prompt("对话内容", "", None);
        assert!(initial.contains("<conversation>\n对话内容\n</conversation>"));
        assert!(initial.contains("## 目标"));
        assert!(!initial.contains("<previous-summary>"));

        let updated =
            build_compaction_prompt("新增对话", "保留端口配置", Some("## 目标\n- 旧目标"));
        assert!(updated.contains("<previous-summary>\n## 目标\n- 旧目标\n</previous-summary>"));
        assert!(updated.contains("保留端口配置"));
        assert!(updated.contains("合并进"));
    }

    #[test]
    fn summary_model_spec_keeps_target_window_and_output_limit() {
        let target = ModelTarget {
            protocol: ProviderProtocol::OpenAi,
            base_url: String::new(),
            api_key: String::new(),
            model: "test-model".to_owned(),
            vision: false,
            effort: Some(ThinkingEffort::Low),
            thinking_switch: ThinkingSwitch::default(),
            max_tokens: Some(2048),
            context_window: 32768,
        };
        let spec = summary_model_spec(&target).expect("应能构造摘要模型规格");
        assert_eq!(spec.context_window, Some(32768));
        assert_eq!(spec.max_output_tokens, Some(2048));
    }
}
