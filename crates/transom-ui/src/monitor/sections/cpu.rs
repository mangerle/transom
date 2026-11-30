//! CPU 监控板块（包含负载、细分状态、走势与核心图表）。

use crate::monitor::MonitorPalette;
use crate::monitor::components::{CollapsibleCard, render_percent_sparkline};
use crate::monitor::types::usage_bar;
use crate::palette::Palette;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use transom_core::SystemStats;
use transom_ui_icons::AppIcon;
use transom_ui_icons::CustomIcon;

use crate::monitor::MonitorView;

impl MonitorView {
    /// 渲染 CPU 处理器监控卡片。
    pub(crate) fn render_cpu_section_card(
        &self,
        stats: &SystemStats,
        cx: &mut Context<Self>,
        p: &Palette,
    ) -> AnyElement {
        let collapsed = self.state.collapse.cpu;
        let colors = MonitorPalette::new(p);
        let color = colors.cpu_color(stats.cpu_percent, p);

        // 折叠态紧凑摘要：负载只有采到真值时才显示（Windows 恒为 0，直接省掉）。
        let summary = h_flex()
            .gap_2()
            .text_xs()
            .when(stats.capabilities.load_average, |this| {
                this.child(
                    div().text_color(p.muted_foreground).child(
                        rust_i18n::t!(
                            "monitor.cpu_section.load_summary",
                            load = format!("{:.2}", stats.load_avg.0)
                        )
                        .to_string(),
                    ),
                )
            })
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(format!("{:.0}%", stats.cpu_percent)),
            );

        // 展开态详细内容
        let mut content = v_flex()
            .gap_2p5()
            .child(render_cpu_metrics(stats, color, p));

        if let Some(trend) = self.render_cpu_trend(color, p) {
            content = content.child(trend);
        }

        if let Some(cores) = render_cpu_cores(stats, &colors, p) {
            content = content.child(cores);
        }

        CollapsibleCard::new(
            "card-cpu",
            AppIcon::Custom(CustomIcon::CPU),
            rust_i18n::t!("monitor.cpu").to_string(),
        )
        .accent(colors.cpu)
        .collapsed(collapsed)
        .summary(summary)
        .summary_always(true)
        .content(content)
        .render(
            p,
            cx.listener(|this, _, _, cx| {
                let expanded = this.toggle_collapse("cpu");
                let collapse = this.collapse_snapshot();
                cx.notify();
                cx.emit(crate::monitor::MonitorPanelEvent::CollapseChanged {
                    collapse,
                    expanded_processes: expanded,
                });
                cx.notify();
            }),
        )
    }

    /// CPU 历史走势；无采样时不渲染。
    fn render_cpu_trend(&self, color: Hsla, p: &Palette) -> Option<AnyElement> {
        let history: Vec<f32> = self.state.cpu_history.iter().copied().collect();
        if history.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted_foreground)
                        .child(rust_i18n::t!("monitor.cpu_section.load_trend").to_string()),
                )
                .child(render_percent_sparkline(
                    &history,
                    44.0,
                    color,
                    p.muted,
                    self.state.chart_type,
                ))
                .into_any_element(),
        )
    }
}

/// CPU 顶层指标：总使用率、平均负载与 User/System/I/O Wait 细分。
fn render_cpu_metrics(stats: &SystemStats, color: Hsla, p: &Palette) -> AnyElement {
    // 顶层总进度条与即时百分比
    let mut content = v_flex();
    content = content
        .child(
            h_flex()
                .justify_between()
                .text_xs()
                .child(
                    div()
                        .text_color(p.muted_foreground)
                        .child(rust_i18n::t!("monitor.cpu").to_string()),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(format!("{:.1}%", stats.cpu_percent)),
                ),
        )
        .child(usage_bar(stats.cpu_percent / 100.0, color, p));

    // 系统平均负载 (1m, 5m, 15m)：Windows 没有该指标，隐藏而不是显示零。
    content = content.when(stats.capabilities.load_average, |this| {
        this.child(
            h_flex()
                .justify_between()
                .text_xs()
                .child(
                    div()
                        .text_color(p.muted_foreground)
                        .child(rust_i18n::t!("monitor.load_avg").to_string()),
                )
                .child(div().text_color(p.foreground).child(format!(
                    "{:.2}, {:.2}, {:.2}",
                    stats.load_avg.0, stats.load_avg.1, stats.load_avg.2
                ))),
        )
    });

    // 细分状态 (User / System / I/O Wait)：只有数据源明确支持时才展示。
    content = content.when(stats.capabilities.cpu_breakdown, |this| {
        this.child(
            h_flex()
                .justify_between()
                .text_xs()
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_color(p.muted_foreground)
                                .child(rust_i18n::t!("monitor.cpu_section.user").to_string()),
                        )
                        .child(
                            div()
                                .text_color(p.foreground)
                                .child(format!("{:.1}%", stats.cpu_user_percent)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_color(p.muted_foreground)
                                .child(rust_i18n::t!("monitor.cpu_section.system").to_string()),
                        )
                        .child(
                            div()
                                .text_color(p.foreground)
                                .child(format!("{:.1}%", stats.cpu_system_percent)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_color(p.muted_foreground)
                                .child(rust_i18n::t!("monitor.cpu_section.iowait").to_string()),
                        )
                        .child(
                            div()
                                .text_color(if stats.cpu_iowait_percent > 20.0 {
                                    p.danger
                                } else {
                                    p.foreground
                                })
                                .child(format!("{:.1}%", stats.cpu_iowait_percent)),
                        ),
                ),
        )
    });

    content.into_any_element()
}

/// 各核心负载分布柱；无核心数据时返回 None。
fn render_cpu_cores(
    stats: &SystemStats,
    colors: &MonitorPalette,
    p: &Palette,
) -> Option<AnyElement> {
    if stats.cpu_cores.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .gap_1()
            .child(
                div().text_xs().text_color(p.muted_foreground).child(
                    rust_i18n::t!(
                        "monitor.cpu_section.core_distribution",
                        count = stats.cpu_cores.len()
                    )
                    .to_string(),
                ),
            )
            .child(
                h_flex()
                    .h(px(32.0))
                    .w_full()
                    .overflow_hidden()
                    .items_end()
                    .gap_0p5()
                    .children(stats.cpu_cores.iter().enumerate().map(|(index, core)| {
                        let fraction = (core.percent / 100.0).clamp(0.0, 1.0);
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px((32.0 * fraction).max(2.0)))
                            .rounded_t_xs()
                            .bg(colors.core_color(index, core.percent, p))
                    })),
            )
            .into_any_element(),
    )
}
