//! 运行监管层：模型调用空闲超时、可重试错误分类与退避重试策略。
//!
//! 设计原理（Why）：内置 Agent 过去只有用户取消令牌，没有请求级超时与瞬时错误恢复；
//! 将运行限制与错误分类独立成模块后，运行循环只负责事件语义，所有调用都受统一
//! 截止时间与重试预算约束，且重试仅发生在尚未向用户产生任何可见输出的阶段。

use std::time::Duration;

use transom_ai_contracts::error::AiError;

/// 单次运行的时间与重试上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunLimits {
    /// 模型流两次事件之间的最大空闲时长；0 表示不设空闲超时。
    pub model_idle_timeout: Duration,
    /// 首个模型调用尚未产生可见输出时允许的瞬时错误重试次数。
    pub max_transient_retries: usize,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            model_idle_timeout: Duration::from_secs(300),
            max_transient_retries: 2,
        }
    }
}

/// 模型调用错误是否属于可安全重试的瞬时故障（限流、网关/服务过载、连接抖动、超时）。
pub(crate) fn is_transient_model_error(error: &AiError) -> bool {
    match error {
        AiError::Timeout { .. } => true,
        AiError::ModelCallFailed { reason, .. } => is_transient_reason(reason),
        _ => false,
    }
}

fn is_transient_reason(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    const MARKERS: [&str; 17] = [
        "429",
        "rate limit",
        "rate_limit",
        "too many requests",
        "500",
        "502",
        "503",
        "504",
        "overloaded",
        "service unavailable",
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "connection closed",
        "temporarily unavailable",
        "try again",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// 第 `attempt` 次重试前的指数退避等待时长（秒）。
pub(crate) fn transient_retry_delay(attempt: usize) -> Duration {
    let seconds = 2u64.saturating_pow(u32::try_from(attempt.saturating_sub(1)).unwrap_or(0));
    Duration::from_secs(seconds.min(30))
}

#[cfg(test)]
mod tests {
    use super::{RunLimits, is_transient_model_error, transient_retry_delay};
    use std::time::Duration;
    use transom_ai_contracts::error::AiError;

    #[test]
    fn transient_error_classifier_separates_rate_limits_from_context_overflow() {
        assert!(is_transient_model_error(&AiError::ModelCallFailed {
            protocol: "openai".to_owned(),
            model: "m".to_owned(),
            reason: "HTTP 429 rate limit exceeded".to_owned(),
        }));
        assert!(is_transient_model_error(&AiError::Timeout {
            operation: "模型响应".to_owned(),
            timeout_secs: 300,
        }));
        assert!(!is_transient_model_error(&AiError::ModelCallFailed {
            protocol: "openai".to_owned(),
            model: "m".to_owned(),
            reason: "413 payload too large".to_owned(),
        }));
        assert_eq!(RunLimits::default().max_transient_retries, 2);
        assert_eq!(transient_retry_delay(1), Duration::from_secs(1));
        assert_eq!(transient_retry_delay(2), Duration::from_secs(2));
    }
}
