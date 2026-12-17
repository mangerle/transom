//! 上下文占用统计：基于“模型实际可见上下文”的增量账本与供应商用量校准。
//!
//! 设计原理（Why）：
//! - 旧实现按原始会话条目直接累加且使用 `字符 / 3` 粗估，与真正发送给模型的历史
//!   （会截断工具输出、忽略思考/审计节点、必要时压缩）不一致，并且 Rig 与 ACP 使用
//!   不同口径，导致“已用总量”和“构成拆解”互相矛盾；
//! - 本模块把上下文统计统一为一个账本：
//!   1. Rig 模式按 `extract_turn_pairs` 完全相同的模型可见规则累计系统、记忆、工具定义、
//!      历史、截断后的工具输出与当前请求图片；
//!   2. ACP 模式只统计本端真正发送的 prompt 与图片，不虚构外部 Agent 的内部历史，
//!      外部 Agent 托管部分统一归入 `other_tokens`；
//!   3. 一旦供应商上报了可靠的 prompt+completion 用量，以其作为权威总量并按比例
//!      归一化各分项，保证 `used_tokens == 各分项之和` 且总量与真实模型用量一致；
//!   4. 未上报用量时返回本地估算并标记来源为 [`AiContextUsageSource::Estimated`]。

use transom_ai_contracts::session::{SessionEntry, SessionEntryKind};
use transom_core::{AiContextBreakdownDto, AiContextUsageSource};

use crate::compaction::{entries_since_last_compaction, estimate_tokens};
use crate::context_ledger::project_entry;
use transom_ai_contracts::COMPACTION_SUMMARY_PREFIX;

pub use crate::context_ledger::IMAGE_TOKEN_ESTIMATE;

/// Rig 运行上下文账本的初始化参数对象。
pub struct RigContextSeed<'a> {
    /// 不含记忆段的系统提示词估算 Token。
    pub system_tokens: u32,
    /// 记忆段（全局 + 主机）估算 Token。
    pub memory_tokens: u32,
    /// 工具 Schema 估算 Token（与实际装配计划一致）。
    pub tools_tokens: u32,
    pub context_window: u32,
    /// 初始历史分支（尚未包含本轮用户提问）。
    pub history: &'a [SessionEntry],
    /// 当前请求携带的图片张数（历史消息图片不会回放给模型）。
    pub prompt_images: usize,
}

/// ACP 运行上下文账本的初始化参数对象。
pub struct AcpContextSeed<'a> {
    /// 本端真正发送给外部 Agent 的 prompt 文本。
    pub prompt: &'a str,
    /// 本端同时发送的图片张数。
    pub image_count: usize,
    pub context_window: u32,
}

/// 单轮模型调用结束后用于校准账本的供应商用量。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextTurnUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// 供应商是否同时上报了可靠的输入与输出 Token。
    pub usage_reported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountingMode {
    Rig,
    Acp,
}

/// 统一上下文占用账本：同时服务 Rig 与 ACP 运行路径。
#[derive(Clone, Debug)]
pub struct ContextBudgetTracker {
    mode: AccountingMode,
    context_window: u32,
    system_tokens: u32,
    memory_tokens: u32,
    tools_tokens: u32,
    history_tokens: u32,
    tool_output_tokens: u32,
    image_tokens: u32,
}

impl ContextBudgetTracker {
    /// 构造 Rig 运行账本，并按模型可见历史规则回放初始分支。
    pub fn new_rig(seed: RigContextSeed<'_>) -> Self {
        let mut tracker = Self {
            mode: AccountingMode::Rig,
            context_window: seed.context_window,
            system_tokens: seed.system_tokens,
            memory_tokens: seed.memory_tokens,
            tools_tokens: seed.tools_tokens,
            history_tokens: 0,
            tool_output_tokens: 0,
            image_tokens: image_tokens_for(seed.prompt_images),
        };
        let refs: Vec<&SessionEntry> = seed.history.iter().collect();
        for entry in entries_since_last_compaction(&refs) {
            tracker.record_entry(entry);
        }
        tracker
    }

    /// 构造 ACP 运行账本，仅统计本端发送的 prompt 与图片。
    pub fn new_acp(seed: AcpContextSeed<'_>) -> Self {
        Self {
            mode: AccountingMode::Acp,
            context_window: seed.context_window,
            system_tokens: 0,
            memory_tokens: 0,
            tools_tokens: 0,
            history_tokens: estimate_tokens(seed.prompt),
            tool_output_tokens: 0,
            image_tokens: image_tokens_for(seed.image_count),
        }
    }

    /// 计入一条新持久化的会话记录。
    ///
    /// 与 `context_ledger` 共用同一投影规则：忽略思考/审计/头部；工具记录与图片按回放
    /// 规则计入；遇到压缩节点重置旧历史，仅保留摘要与之后内容。
    pub fn record_entry(&mut self, entry: &SessionEntry) {
        if self.mode != AccountingMode::Rig {
            return;
        }
        if matches!(entry.kind, SessionEntryKind::Compaction { .. }) {
            if let Some(projected) = project_entry(entry, 0) {
                self.history_tokens = projected.history_tokens;
            }
            self.tool_output_tokens = 0;
            self.image_tokens = 0;
            return;
        }
        if let Some(projected) = project_entry(entry, 0) {
            self.history_tokens = self.history_tokens.saturating_add(projected.history_tokens);
            self.tool_output_tokens = self
                .tool_output_tokens
                .saturating_add(projected.tool_output_tokens);
            self.image_tokens = self.image_tokens.saturating_add(projected.image_tokens);
        }
    }

    /// 生成本轮结束时的上下文统计快照。
    ///
    /// 供应商上报可靠用量时，以 `input_tokens + output_tokens` 为权威总量并按比例
    /// 归一化各分项；否则使用本地估算总量。无论哪条路径都保证
    /// `used_tokens` 等于所有分项之和。
    pub fn finalize_turn(&self, usage: ContextTurnUsage) -> AiContextBreakdownDto {
        let reported_total = u32::try_from(usage.input_tokens.saturating_add(usage.output_tokens))
            .unwrap_or(u32::MAX);
        let calibrated = usage.usage_reported && reported_total > 0;
        match self.mode {
            AccountingMode::Rig => self.finalize_rig(calibrated, reported_total),
            AccountingMode::Acp => self.finalize_acp(calibrated, reported_total),
        }
    }

    fn finalize_rig(&self, calibrated: bool, reported_total: u32) -> AiContextBreakdownDto {
        let parts = [
            self.system_tokens,
            self.memory_tokens,
            self.tools_tokens,
            self.history_tokens,
            self.tool_output_tokens,
            self.image_tokens,
        ];
        let estimated_total = parts.iter().copied().fold(0u32, u32::saturating_add);
        if calibrated && estimated_total > 0 {
            let scaled = scale_parts_to_total(parts, reported_total);
            return build_dto(
                reported_total,
                scaled,
                0,
                self.context_window,
                AiContextUsageSource::ProviderCalibrated,
            );
        }
        if calibrated {
            return build_dto(
                reported_total,
                [0; 6],
                reported_total,
                self.context_window,
                AiContextUsageSource::ProviderCalibrated,
            );
        }
        build_dto(
            estimated_total,
            parts,
            0,
            self.context_window,
            AiContextUsageSource::Estimated,
        )
    }

    fn finalize_acp(&self, calibrated: bool, reported_total: u32) -> AiContextBreakdownDto {
        let known_parts = [
            0,
            0,
            0,
            self.history_tokens,
            self.tool_output_tokens,
            self.image_tokens,
        ];
        let known_total = self
            .history_tokens
            .saturating_add(self.tool_output_tokens)
            .saturating_add(self.image_tokens);
        if calibrated {
            if reported_total >= known_total {
                let other = reported_total.saturating_sub(known_total);
                return build_dto(
                    reported_total,
                    known_parts,
                    other,
                    self.context_window,
                    AiContextUsageSource::ProviderCalibrated,
                );
            }
            let scaled = scale_parts_to_total(known_parts, reported_total);
            return build_dto(
                reported_total,
                scaled,
                0,
                self.context_window,
                AiContextUsageSource::ProviderCalibrated,
            );
        }
        build_dto(
            known_total,
            known_parts,
            0,
            self.context_window,
            AiContextUsageSource::Estimated,
        )
    }

    /// 返回当前上下文窗口上限。
    pub fn context_window(&self) -> u32 {
        self.context_window
    }
}

fn image_tokens_for(count: usize) -> u32 {
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    count.saturating_mul(IMAGE_TOKEN_ESTIMATE)
}

fn scale_parts_to_total(parts: [u32; 6], total: u32) -> [u32; 6] {
    let sum: u64 = parts.iter().map(|value| u64::from(*value)).sum();
    if sum == 0 || total == 0 {
        return [0; 6];
    }
    let mut out = [0u32; 6];
    let mut allocated = 0u64;
    for (index, value) in parts.iter().enumerate() {
        let scaled = (u64::from(*value) * u64::from(total)) / sum;
        out[index] = u32::try_from(scaled).unwrap_or(u32::MAX);
        allocated = allocated.saturating_add(u64::from(out[index]));
    }
    let remainder = u64::from(total).saturating_sub(allocated);
    if remainder > 0
        && let Some((largest_index, _)) = parts.iter().enumerate().max_by_key(|(_, value)| **value)
    {
        let remainder = u32::try_from(remainder).unwrap_or(u32::MAX);
        out[largest_index] = out[largest_index].saturating_add(remainder);
    }
    out
}

fn build_dto(
    used_tokens: u32,
    parts: [u32; 6],
    other_tokens: u32,
    context_window: u32,
    source: AiContextUsageSource,
) -> AiContextBreakdownDto {
    AiContextBreakdownDto {
        used_tokens,
        system_tokens: parts[0],
        memory_tokens: parts[1],
        tools_tokens: parts[2],
        history_tokens: parts[3],
        tool_output_tokens: parts[4],
        image_tokens: parts[5],
        other_tokens,
        context_window,
        source,
    }
}

/// 手动压缩完成后，基于压缩前快照重新计算压缩后的上下文统计。
///
/// 设计原理（Why）：
/// - 手动压缩只追加一个 `Compaction` 节点，不触发新的模型调用，因此没有供应商用量可校准；
/// - Rig 上下文在压缩后只剩“系统提示词 + 记忆 + 工具定义 + 压缩摘要”，历史工具输出与
///   图片被清空，系统/记忆/工具沿用压缩前已校准的分项值；
/// - ACP 外部 Agent 的上下文由其自行管理，本地压缩不会改变外部上下文，直接保留原快照；
/// - 结果标记为本地估算来源，直到下一轮模型调用用真实用量再次校准。
pub fn context_breakdown_after_compaction(
    previous: Option<&AiContextBreakdownDto>,
    summary: &str,
    context_window: u32,
) -> AiContextBreakdownDto {
    context_breakdown_after_compaction_with_retained(
        previous,
        summary,
        std::iter::empty(),
        context_window,
    )
}

/// 压缩后上下文统计快照：摘要替换旧历史，同时保留 `retained` 尾部记录的可见 Token。
///
/// 自动压缩保留最近消息段时使用；手动压缩传入空迭代器，行为等价于仅保留摘要。
pub fn context_breakdown_after_compaction_with_retained<'a>(
    previous: Option<&AiContextBreakdownDto>,
    summary: &str,
    retained: impl IntoIterator<Item = &'a SessionEntry>,
    context_window: u32,
) -> AiContextBreakdownDto {
    let external_acp = previous.is_some_and(|previous| {
        previous.other_tokens > 0
            || (previous.system_tokens == 0
                && previous.memory_tokens == 0
                && previous.tools_tokens == 0
                && previous.used_tokens > 0)
    });
    if external_acp && let Some(previous) = previous {
        return previous.clone();
    }
    let rendered = format!("{COMPACTION_SUMMARY_PREFIX}{summary}");
    let mut history_tokens = estimate_tokens(&rendered);
    let mut tool_output_tokens = 0u32;
    let mut image_tokens = 0u32;
    for entry in retained {
        if let Some(projected) = project_entry(entry, 0) {
            history_tokens = history_tokens.saturating_add(projected.history_tokens);
            tool_output_tokens = tool_output_tokens.saturating_add(projected.tool_output_tokens);
            image_tokens = image_tokens.saturating_add(projected.image_tokens);
        }
    }
    let (system_tokens, memory_tokens, tools_tokens, window) =
        previous.map_or((0, 0, 0, context_window.max(1)), |previous| {
            let window = if previous.context_window > 0 {
                previous.context_window
            } else {
                context_window.max(1)
            };
            (
                previous.system_tokens,
                previous.memory_tokens,
                previous.tools_tokens,
                window,
            )
        });
    let parts = [
        system_tokens,
        memory_tokens,
        tools_tokens,
        history_tokens,
        tool_output_tokens,
        image_tokens,
    ];
    let used_tokens = parts.iter().copied().fold(0u32, u32::saturating_add);
    build_dto(
        used_tokens,
        parts,
        0,
        window,
        AiContextUsageSource::Estimated,
    )
}

/// 从会话条目中读取最近一条可用的上下文统计快照（压缩节点或助手消息用量）。
pub fn latest_context_breakdown(entries: &[SessionEntry]) -> Option<&AiContextBreakdownDto> {
    entries.iter().rev().find_map(|entry| match &entry.kind {
        SessionEntryKind::Message {
            usage: Some(usage), ..
        } => usage.context_breakdown.as_ref(),
        SessionEntryKind::Compaction {
            context_breakdown, ..
        } => context_breakdown.as_ref(),
        _ => None,
    })
}

/// 生成本地结构化压缩摘要（支持附带用户指定的保留重点 `focus_instructions`）。
pub fn build_local_compaction_summary(
    entries: &[&SessionEntry],
    focus_instructions: &str,
) -> String {
    let effective = entries_since_last_compaction(entries);
    let mut lines = Vec::new();
    if !focus_instructions.trim().is_empty() {
        lines.push(format!("保留重点：{}", focus_instructions.trim()));
    }
    let mut recent_msgs = Vec::new();
    let mut recent_tools = Vec::new();
    for entry in effective {
        match &entry.kind {
            SessionEntryKind::Message { role, text, .. } => {
                let who = match role {
                    transom_ai_contracts::session::ChatRole::User => "用户",
                    transom_ai_contracts::session::ChatRole::Assistant => "助手",
                };
                let snippet: String = text.chars().take(160).collect();
                recent_msgs.push(format!("- [{who}] {snippet}"));
            }
            SessionEntryKind::ToolRecord {
                tool_name,
                summary,
                ok,
                ..
            } => {
                let mark = if *ok { "成功" } else { "失败" };
                recent_tools.push(format!("- `{tool_name}` ({mark}): {summary}"));
            }
            _ => {}
        }
    }
    if !recent_msgs.is_empty() {
        let start = recent_msgs.len().saturating_sub(6);
        lines.push("关键对话摘要：".to_owned());
        lines.extend(recent_msgs[start..].iter().cloned());
    }
    if !recent_tools.is_empty() {
        let start = recent_tools.len().saturating_sub(8);
        lines.push("关键工具操作：".to_owned());
        lines.extend(recent_tools[start..].iter().cloned());
    }
    if lines.is_empty() {
        "已执行手动上下文压缩。".to_owned()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AcpContextSeed, ContextBudgetTracker, ContextTurnUsage, IMAGE_TOKEN_ESTIMATE,
        RigContextSeed,
    };
    use transom_ai_contracts::COMPACTION_SUMMARY_PREFIX;
    use transom_ai_contracts::session::{ChatRole, SessionEntry, SessionEntryKind};
    use transom_core::AiContextUsageSource;

    fn message(role: ChatRole, text: &str) -> SessionEntry {
        SessionEntry::new(
            None,
            SessionEntryKind::Message {
                role,
                text: text.to_owned(),
                images: Vec::new(),
                model: None,
                tokens_per_sec: None,
                usage: None,
            },
        )
    }

    fn tool(summary: &str, output: &str) -> SessionEntry {
        SessionEntry::new(
            None,
            SessionEntryKind::ToolRecord {
                tool_name: "remote_exec".to_owned(),
                summary: summary.to_owned(),
                output: output.to_owned(),
                ok: true,
                duration_ms: 0,
                approved: Some(true),
                diff_preview: None,
                revert_target_path: None,
                revert_backup_path: None,
            },
        )
    }

    #[test]
    fn rig_breakdown_uses_model_visible_history_rules_and_sums_to_used() {
        let entries = vec![
            message(ChatRole::User, "请检查 nginx 状态"),
            SessionEntry::new(
                None,
                SessionEntryKind::Reasoning {
                    text: "这段思考不会回放给模型".to_owned(),
                },
            ),
            tool("systemctl status nginx", &"日志".repeat(2_000)),
        ];
        let tracker = ContextBudgetTracker::new_rig(RigContextSeed {
            system_tokens: 100,
            memory_tokens: 20,
            tools_tokens: 300,
            context_window: 128_000,
            history: &entries,
            prompt_images: 1,
        });
        let dto = tracker.finalize_turn(ContextTurnUsage::default());
        assert_eq!(dto.source, AiContextUsageSource::Estimated);
        assert_eq!(dto.history_tokens, {
            let refs: Vec<&SessionEntry> = entries.iter().collect();
            let mut expected = 0;
            for entry in refs {
                if let SessionEntryKind::Message { text, .. } = &entry.kind {
                    expected += crate::compaction::estimate_tokens(text);
                }
            }
            let prefix = "[工具记录 remote_exec (成功)]\n请求: systemctl status nginx\n输出:\n";
            expected += crate::compaction::estimate_tokens(prefix);
            expected
        });
        assert!(dto.tool_output_tokens > 0);
        assert_eq!(dto.image_tokens, IMAGE_TOKEN_ESTIMATE);
        assert_eq!(dto.used_tokens, dto.component_sum());
        assert_eq!(dto.other_tokens, 0);
    }

    #[test]
    fn provider_usage_calibrates_total_and_keeps_breakdown_sum_consistent() {
        let entries = vec![
            message(ChatRole::User, "问题"),
            tool("uptime", "load 0.1"),
            message(ChatRole::Assistant, "回答"),
        ];
        let tracker = ContextBudgetTracker::new_rig(RigContextSeed {
            system_tokens: 120,
            memory_tokens: 30,
            tools_tokens: 400,
            context_window: 64_000,
            history: &entries,
            prompt_images: 0,
        });
        let dto = tracker.finalize_turn(ContextTurnUsage {
            input_tokens: 2_000,
            output_tokens: 300,
            usage_reported: true,
        });
        assert_eq!(dto.source, AiContextUsageSource::ProviderCalibrated);
        assert_eq!(dto.used_tokens, 2_300);
        assert_eq!(dto.component_sum(), 2_300);
        assert!(dto.system_tokens > 0);
        assert!(dto.tools_tokens > 0);
        assert_eq!(dto.context_window, 64_000);
    }

    #[test]
    fn acp_counts_only_sent_prompt_and_attributes_external_context_to_other() {
        let tracker = ContextBudgetTracker::new_acp(AcpContextSeed {
            prompt: "请检查服务状态",
            image_count: 1,
            context_window: 200_000,
        });
        let estimated = tracker.finalize_turn(ContextTurnUsage::default());
        assert_eq!(estimated.source, AiContextUsageSource::Estimated);
        assert_eq!(estimated.image_tokens, IMAGE_TOKEN_ESTIMATE);
        assert_eq!(estimated.other_tokens, 0);
        assert_eq!(estimated.used_tokens, estimated.component_sum());

        // ACP 本地记录不应影响外部 Agent 账本。
        let mut tracker = tracker;
        tracker.record_entry(&message(ChatRole::User, "本地历史不应入账"));
        let calibrated = tracker.finalize_turn(ContextTurnUsage {
            input_tokens: 5_000,
            output_tokens: 200,
            usage_reported: true,
        });
        assert_eq!(calibrated.source, AiContextUsageSource::ProviderCalibrated);
        assert_eq!(calibrated.used_tokens, 5_200);
        assert_eq!(calibrated.component_sum(), 5_200);
        assert!(calibrated.other_tokens > 0);
    }

    #[test]
    fn compaction_resets_history_accounting() {
        let mut tracker = ContextBudgetTracker::new_rig(RigContextSeed {
            system_tokens: 10,
            memory_tokens: 0,
            tools_tokens: 0,
            context_window: 1_000,
            history: &[],
            prompt_images: 0,
        });
        tracker.record_entry(&message(ChatRole::User, "旧问题"));
        tracker.record_entry(&SessionEntry::new(
            None,
            SessionEntryKind::Compaction {
                summary: "摘要".to_owned(),
                first_kept_entry_id: String::new(),
                context_breakdown: None,
            },
        ));
        let dto = tracker.finalize_turn(ContextTurnUsage::default());
        assert_eq!(
            dto.history_tokens,
            crate::compaction::estimate_tokens(&format!("{COMPACTION_SUMMARY_PREFIX}摘要"))
        );
        assert_eq!(dto.tool_output_tokens, 0);
    }
}

#[cfg(test)]
#[test]
fn compaction_snapshot_drops_history_outputs_but_keeps_prompt_buckets() {
    use super::context_breakdown_after_compaction;
    use transom_core::{AiContextBreakdownDto, AiContextUsageSource};
    let previous = AiContextBreakdownDto {
        used_tokens: 4_000,
        system_tokens: 500,
        memory_tokens: 100,
        tools_tokens: 600,
        history_tokens: 1_500,
        tool_output_tokens: 1_100,
        image_tokens: 200,
        other_tokens: 0,
        context_window: 64_000,
        source: AiContextUsageSource::ProviderCalibrated,
    };
    let next = context_breakdown_after_compaction(Some(&previous), "压缩摘要", 32_000);
    assert_eq!(next.system_tokens, 500);
    assert_eq!(next.memory_tokens, 100);
    assert_eq!(next.tools_tokens, 600);
    assert_eq!(next.tool_output_tokens, 0);
    assert_eq!(next.image_tokens, 0);
    assert_eq!(next.context_window, 64_000);
    assert_eq!(next.used_tokens, next.component_sum());
    assert_eq!(next.source, AiContextUsageSource::Estimated);

    let acp_previous = AiContextBreakdownDto {
        used_tokens: 5_000,
        other_tokens: 4_000,
        history_tokens: 1_000,
        ..Default::default()
    };
    let acp_next =
        super::context_breakdown_after_compaction(Some(&acp_previous), "压缩摘要", 128_000);
    assert_eq!(acp_next, acp_previous);
}
