//! 通用可折叠卡片组件（Collapsible Card）。

use crate::palette::Palette;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::collapsible::Collapsible;
use gpui_kit::*;
use transom_ui_icons::AppIcon;
use transom_ui_icons::AppIconElement;
use transom_ui_icons::UiIcon;

/// 监控板块的可折叠卡片。
pub(crate) struct CollapsibleCard {
    id: ElementId,
    icon: AppIcon,
    /// 标题图标的类别色；不设置时沿用全局主强调色。
    accent: Option<Hsla>,
    title: String,
    collapsed: bool,
    summary: Option<AnyElement>,
    /// 展开时也在标题栏保留摘要。
    ///
    /// 列表类卡片（进程、端口）的计数与筛选结果在展开后仍然是关键信息，
    /// 收起时才显示会导致"展开后看不到总数"，也让两个状态的排版不一致。
    summary_always: bool,
    content: Option<AnyElement>,
}

impl CollapsibleCard {
    pub(crate) fn new(id: impl Into<ElementId>, icon: AppIcon, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            icon,
            accent: None,
            title: title.into(),
            collapsed: false,
            summary: None,
            summary_always: false,
            content: None,
        }
    }

    pub(crate) fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// 设置标题图标的资源类别色。
    pub(crate) fn accent(mut self, accent: Hsla) -> Self {
        self.accent = Some(accent);
        self
    }

    pub(crate) fn summary(mut self, summary: impl IntoElement) -> Self {
        self.summary = Some(summary.into_any_element());
        self
    }

    pub(crate) fn summary_always(mut self, always: bool) -> Self {
        self.summary_always = always;
        self
    }

    pub(crate) fn content(mut self, content: impl IntoElement) -> Self {
        self.content = Some(content.into_any_element());
        self
    }

    pub(crate) fn render<F>(self, p: &Palette, on_toggle: F) -> AnyElement
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        let arrow_icon = if self.collapsed {
            AppIcon::Ui(UiIcon::CHEVRON_RIGHT)
        } else {
            AppIcon::Ui(UiIcon::CHEVRON_DOWN)
        };

        let mut card = v_flex()
            .id(self.id.clone())
            .w_full()
            .overflow_hidden()
            .rounded_md()
            .border_1()
            .border_color(p.border.opacity(0.65))
            // 卡片只做极弱的表面提亮：它承载整屏指标，用交互态强度（surface.active）
            // 会把整片内容区染成灰底；这里取最弱的 ghost 档，只留可感知的层次。
            .bg(p.surface.ghost);

        // 标题栏：点击整行可切换折叠/展开
        let mut header = h_flex()
            .id(format!("{}-header", self.id))
            .w_full()
            .h(px(32.0))
            .px_2p5()
            .justify_between()
            .items_center()
            .rounded_t_md()
            .cursor_pointer()
            .hover(|s| s.bg(p.surface.pressed))
            .on_click(on_toggle)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .min_w_0()
                    .flex_shrink_1()
                    .child(
                        AppIconElement::new(self.icon)
                            .small()
                            .text_color(self.accent.unwrap_or(p.primary)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.foreground)
                            .truncate()
                            .child(self.title),
                    ),
            );

        let mut right_side = h_flex().gap_2().items_center().flex_shrink_0();
        if (self.collapsed || self.summary_always)
            && let Some(summary) = self.summary
        {
            right_side = right_side.child(summary);
        }
        right_side = right_side.child(
            AppIconElement::new(arrow_icon)
                .xsmall()
                .text_color(p.muted_foreground),
        );

        header = header.child(right_side);
        card = card.child(header);

        if let Some(content) = self.content {
            let content_box = div()
                .w_full()
                .overflow_hidden()
                .p_2p5()
                .border_t_1()
                .border_color(p.stroke.medium)
                .child(content);
            card = card.child(
                Collapsible::new()
                    .open(!self.collapsed)
                    .content(content_box),
            );
        }

        card.into_any_element()
    }
}
