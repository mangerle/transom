//! ACP 能力与动态配置项的跨层共享 DTO。
//!
//! 设计原理（Why）：这些类型同时出现在控制平面事件、契约层持久化配置与界面
//! 状态中，定义在核心契约层可避免事件层反向依赖 AI 契约 crate。

use serde::{Deserialize, Serialize};

/// ACP 会话声明的能力集合。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpCapabilities {
    /// 是否支持 `session/load` 恢复并回放既有会话。
    #[serde(default)]
    pub load_session: bool,
    /// 是否支持 `session/resume` 恢复会话而不回放历史。
    #[serde(default)]
    pub resume_session: bool,
    /// 是否声明图片输入能力。
    #[serde(default)]
    pub image_input: bool,
}

/// ACP 动态配置项的可选值。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSelectOption {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub label: String,
}

impl AcpSelectOption {
    /// 返回展示标签；未提供标签时回退配置值。
    pub fn display_label(&self) -> &str {
        if self.label.trim().is_empty() {
            &self.value
        } else {
            &self.label
        }
    }
}

/// ACP 协商返回的动态配置项（模型、推理等级、模式等）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpConfigOption {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub current_value: Option<String>,
    #[serde(default)]
    pub options: Vec<AcpSelectOption>,
}

/// ASCII 大小写无关子串匹配，避免在热路径为每次筛选分配小写副本。
fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    !needle.is_empty()
        && hay.len() >= needle.len()
        && hay
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

impl AcpConfigOption {
    /// 判断本配置项是否用于选择模型。
    pub fn is_model_option(&self) -> bool {
        self.category.eq_ignore_ascii_case("model")
            || contains_ascii_case_insensitive(&self.id, "model")
    }

    /// 判断本配置项是否用于选择推理等级/思考强度。
    pub fn is_reasoning_option(&self) -> bool {
        self.category.eq_ignore_ascii_case("thought_level")
            || self.category.eq_ignore_ascii_case("reasoning_effort")
            || contains_ascii_case_insensitive(&self.id, "thought")
            || contains_ascii_case_insensitive(&self.id, "reason")
    }

    /// 判断配置项的类别或 ID 是否命中任意提示词（大小写无关）。
    pub fn matches_hints(&self, categories: &[&str], id_keywords: &[&str]) -> bool {
        categories
            .iter()
            .any(|category| self.category.eq_ignore_ascii_case(category))
            || id_keywords
                .iter()
                .any(|keyword| contains_ascii_case_insensitive(&self.id, keyword))
    }

    /// 判断指定配置值是否属于协商返回的合法选项。
    pub fn accepts_value(&self, value: &str) -> bool {
        self.options.iter().any(|option| option.value == value)
    }

    /// 返回当前值的展示标签。
    pub fn current_label(&self) -> Option<String> {
        let current = self.current_value.as_deref()?;
        Some(
            self.options
                .iter()
                .find(|option| option.value == current)
                .map(|option| option.display_label().to_owned())
                .unwrap_or_else(|| current.to_owned()),
        )
    }

    /// 查找指定值的选项。
    pub fn find_option(&self, value: &str) -> Option<&AcpSelectOption> {
        self.options.iter().find(|option| option.value == value)
    }
}
