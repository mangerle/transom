//! 整机指标不可用时的说明块。
//!
//! 设计原理（Why）：远端 macOS / Windows 没有 `/proc`，采样拿不到 CPU、内存、
//! 磁盘。此时若照常画卡，四张 0% 会让人以为机器空闲；诊断卡更糟——空列表在
//! 语义上是"零个失败服务"，读起来像健康。统一换成一句说明，把"没采集到"
//! 和"确实是零"分开。

use crate::palette::Palette;
use gpui_kit::base::v_flex;
use gpui_kit::*;
use transom_core::SystemStats;
use transom_ui_icons::AppIcon;
use transom_ui_icons::AppIconElement;
use transom_ui_icons::DomainIcon;

/// 指标不可用说明块；`os_name` 为空时退化为不含平台名的通用文案。
pub(crate) fn unsupported_metrics_notice(stats: &SystemStats, p: &Palette) -> AnyElement {
    let detail = if stats.os_name.is_empty() {
        rust_i18n::t!("monitor.metrics_unsupported_generic").to_string()
    } else {
        rust_i18n::t!("monitor.metrics_unsupported", os = &stats.os_name).to_string()
    };
    v_flex()
        .w_full()
        .items_center()
        .justify_center()
        .gap_2()
        .py_8()
        .child(
            AppIconElement::new(AppIcon::Domain(DomainIcon::MONITOR))
                .text_color(p.muted_foreground),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.foreground)
                .child(rust_i18n::t!("monitor.metrics_unsupported_title").to_string()),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.muted_foreground)
                .max_w(px(420.0))
                .child(detail),
        )
        .into_any_element()
}
