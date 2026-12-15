//! Visual identity on top of the component library's theme.

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::*;

pub fn apply_system_theme(window: &mut Window, cx: &mut App) {
    let mode = match window.appearance() {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };
    Theme::change(mode, Some(window), cx);
}

pub fn toggle_theme(window: &mut Window, cx: &mut App) {
    let mode = if cx.theme().is_dark() {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    Theme::change(mode, Some(window), cx);
    window.refresh();
}

/// Method colors: muted, distinct, readable in light and dark mode.
pub fn method_color(method: &str, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    let (h, s) = match method {
        "GET" => (145., 0.55),
        "POST" => (32., 0.85),
        "PUT" => (210., 0.65),
        "PATCH" => (275., 0.45),
        "DELETE" => (0., 0.65),
        "HEAD" | "OPTIONS" => (190., 0.35),
        _ => (0., 0.0),
    };
    hsla(h / 360., s, if dark { 0.65 } else { 0.38 }, 1.)
}

/// Status code color by class.
pub fn status_color(status: u16, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    let l = if dark { 0.62 } else { 0.36 };
    match status {
        200..=299 => hsla(145. / 360., 0.55, l, 1.),
        300..=399 => hsla(210. / 360., 0.65, l, 1.),
        400..=499 => hsla(32. / 360., 0.85, l, 1.),
        _ => hsla(0., 0.65, l, 1.),
    }
}

pub fn success(cx: &App) -> Hsla {
    status_color(200, cx)
}

pub fn failure(cx: &App) -> Hsla {
    status_color(500, cx)
}

pub const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};
