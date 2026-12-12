//! 窗口外观：整扇窗口的透明度与毛玻璃。
//!
//! 这两项都是"整扇窗口"的属性，因此集中在一处：主题按透明度折算表面色，
//! 窗口本身按模式切换背景处理。两者共用同一份全局值，各处渲染不必各自去读
//! 设置，也就不会出现"侧栏半透明、标签栏不透明"的分裂。

use crate::app::app_settings;
use gpui_kit::*;
use transom_core::{WindowBackgroundMode, WindowSettings};

/// 切到半透明或毛玻璃时的默认透明度（百分比）。
///
/// 模式本身不改变界面颜色，若透明度仍是 0，用户会看到"模式切了但界面没变"。
pub(crate) const DEFAULT_WINDOW_TRANSPARENCY: u8 = 30;

/// 窗口外观的当前值；由设置改动时写入全局，渲染各处只读。
#[derive(Clone)]
pub(crate) struct WindowAppearance {
    /// 应用表面色的不透明度系数：1.0 为完全不透明。
    pub(crate) surface_alpha: f32,
}

impl Global for WindowAppearance {}

impl WindowAppearance {
    /// 按设置算出当前外观值。
    pub(crate) fn from_settings(settings: &WindowSettings) -> Self {
        let transparency = settings.window_transparency.min(100);
        Self {
            surface_alpha: 1.0 - f32::from(transparency) / 100.0,
        }
    }
}

/// 把当前窗口外观写入全局；主题与窗口据此渲染。
pub(crate) fn apply_window_appearance(settings: &WindowSettings, cx: &mut App) {
    cx.set_global(WindowAppearance::from_settings(settings));
}

/// 把当前设置重新落到窗口与主题：全局外观值、主题表面色与窗口背景处理。
///
/// 设置实体与外壳共用这一条写路径。放在这里而不是某个 `impl AppShell`
/// 方法上，是因为它只依赖 `Window` 与全局设置，不需要外壳状态。
pub(crate) fn refresh_window(window: &mut Window, cx: &mut App) {
    let window_settings = app_settings(cx).window.clone();
    apply_window_appearance(&window_settings, cx);
    let appearance = app_settings(cx).appearance.clone();
    crate::theme::apply_appearance(&appearance, cx);
    window.set_background_appearance(background_appearance(&window_settings));
}

/// 当前的窗口外观；未设置过时按完全不透明处理。
pub(crate) fn window_appearance(cx: &App) -> Option<WindowAppearance> {
    cx.try_global::<WindowAppearance>().cloned()
}

/// 把设置里的背景模式映射到窗口管理器的背景处理。
///
/// 透明度为 0 时即使模式是“透明”也应走真正的不透明表面：此时没有任何桌面
/// 内容需要透出，继续创建 alpha surface 只会让 Wayland 合成器执行不必要的
/// 透明混合，在高分屏和 120Hz 下会显著增加 GPU 成本。滑块调高后再切回透明。
pub(crate) fn background_appearance(settings: &WindowSettings) -> WindowBackgroundAppearance {
    match settings.window_background {
        WindowBackgroundMode::Blurred => WindowBackgroundAppearance::Blurred,
        WindowBackgroundMode::Opaque | WindowBackgroundMode::Transparent
            if settings.window_transparency == 0 =>
        {
            WindowBackgroundAppearance::Opaque
        }
        WindowBackgroundMode::Opaque | WindowBackgroundMode::Transparent => {
            WindowBackgroundAppearance::Transparent
        }
    }
}

#[cfg(test)]
mod tests {
    use super::background_appearance;
    use gpui_kit::WindowBackgroundAppearance;
    use transom_core::{WindowBackgroundMode, WindowSettings};

    #[test]
    fn zero_transparency_uses_opaque_surface() {
        let mut settings = WindowSettings {
            window_background: WindowBackgroundMode::Transparent,
            window_transparency: 0,
            ..WindowSettings::default()
        };
        assert!(matches!(
            background_appearance(&settings),
            WindowBackgroundAppearance::Opaque
        ));

        settings.window_transparency = 30;
        assert!(matches!(
            background_appearance(&settings),
            WindowBackgroundAppearance::Transparent
        ));

        settings.window_background = WindowBackgroundMode::Blurred;
        assert!(matches!(
            background_appearance(&settings),
            WindowBackgroundAppearance::Blurred
        ));
    }
}
