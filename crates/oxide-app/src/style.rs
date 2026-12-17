//! Oxide's palette and geometry for the native workspace.

use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeConfig, ThemeMode};
use gpui_kit::*;

pub const TOOLBAR_HEIGHT: Pixels = px(44.);
pub const TAB_STRIP_HEIGHT: Pixels = px(36.);
pub const SIDEBAR_ROW_HEIGHT: Pixels = px(28.);
pub const SIDEBAR_WIDTH: Pixels = px(252.);
pub const SIDEBAR_MIN_WIDTH: Pixels = px(180.);
pub const SIDEBAR_MAX_WIDTH: Pixels = px(320.);
pub const STACKED_BREAKPOINT: Pixels = px(1080.);
pub const CONTROL_RADIUS: Pixels = px(4.);

struct Palette {
    window: &'static str,
    sidebar: &'static str,
    editor: &'static str,
    surface: &'static str,
    hover: &'static str,
    selected: &'static str,
    border: &'static str,
    input_border: &'static str,
    text: &'static str,
    secondary: &'static str,
    accent: &'static str,
    accent_hover: &'static str,
    accent_pressed: &'static str,
    focus: &'static str,
    success: &'static str,
    warning: &'static str,
    danger: &'static str,
    info: &'static str,
}

const DARK: Palette = Palette {
    window: "#101113",
    sidebar: "#141518",
    editor: "#191B1F",
    surface: "#202227",
    hover: "#292C32",
    selected: "#352922",
    border: "#30333A",
    input_border: "#646970",
    text: "#F1F2F4",
    secondary: "#A0A5AF",
    accent: "#F28C38",
    accent_hover: "#FFA458",
    accent_pressed: "#D77A30",
    focus: "#F28C38",
    success: "#4AC58B",
    warning: "#E8B45B",
    danger: "#EF646D",
    info: "#91B7FC",
};

const LIGHT: Palette = Palette {
    window: "#F5F5F3",
    sidebar: "#ECEDEA",
    editor: "#FCFCFA",
    surface: "#FFFFFF",
    hover: "#E4E6E2",
    selected: "#F4DFC9",
    border: "#D2D5CF",
    input_border: "#80867E",
    text: "#222620",
    secondary: "#575E55",
    accent: "#F28C38",
    accent_hover: "#FFA458",
    accent_pressed: "#D77A30",
    focus: "#9E460C",
    success: "#166746",
    warning: "#825406",
    danger: "#AB2F3D",
    info: "#275FAD",
};

fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

fn color(hex: &str) -> Hsla {
    rgb(u32::from_str_radix(&hex[1..], 16).expect("valid Oxide palette color")).into()
}

fn configure(base: &ThemeConfig, mode: ThemeMode) -> Rc<ThemeConfig> {
    let p = palette(mode.is_dark());
    let mut config = base.clone();
    config.name = if mode.is_dark() {
        "Oxide Dark"
    } else {
        "Oxide Light"
    }
    .into();
    config.radius = Some(4);
    config.radius_lg = Some(8);
    config.shadow = Some(false);
    let colors = &mut config.colors;
    for (token, value) in [
        (&mut colors.background, p.window),
        (&mut colors.title_bar, p.surface),
        (&mut colors.sidebar, p.sidebar),
        (&mut colors.sidebar_foreground, p.text),
        (&mut colors.sidebar_accent, p.hover),
        (&mut colors.sidebar_border, p.border),
        (&mut colors.popover, p.surface),
        (&mut colors.popover_foreground, p.text),
        (&mut colors.border, p.border),
        (&mut colors.input, p.input_border),
        (&mut colors.foreground, p.text),
        (&mut colors.muted_foreground, p.secondary),
        (&mut colors.secondary, p.surface),
        (&mut colors.secondary_foreground, p.text),
        (&mut colors.secondary_hover, p.hover),
        (&mut colors.accent, p.hover),
        (&mut colors.accent_foreground, p.text),
        (&mut colors.primary, p.accent),
        (&mut colors.primary_foreground, "#24170D"),
        (&mut colors.primary_hover, p.accent_hover),
        (&mut colors.primary_active, p.accent_pressed),
        (&mut colors.ring, p.focus),
        (&mut colors.selection, p.selected),
        (&mut colors.list_active, p.selected),
        (&mut colors.list_active_border, p.focus),
        (&mut colors.list_hover, p.hover),
        (&mut colors.tab_bar, p.surface),
        (&mut colors.tab_bar_segmented, p.hover),
        (&mut colors.tab_active, p.editor),
        (&mut colors.tab_active_foreground, p.text),
        (&mut colors.tab_foreground, p.secondary),
        (&mut colors.success, p.success),
        (
            &mut colors.success_foreground,
            if mode.is_dark() { "#101113" } else { "#FFFFFF" },
        ),
        (&mut colors.warning, p.warning),
        (
            &mut colors.warning_foreground,
            if mode.is_dark() { "#101113" } else { "#FFFFFF" },
        ),
        (&mut colors.danger, p.danger),
        (
            &mut colors.danger_foreground,
            if mode.is_dark() { "#101113" } else { "#FFFFFF" },
        ),
        (&mut colors.info, p.info),
        (
            &mut colors.info_foreground,
            if mode.is_dark() { "#101113" } else { "#FFFFFF" },
        ),
        (&mut colors.link, p.info),
    ] {
        *token = Some(value.into());
    }
    if let Some(editor) = &mut config.highlight {
        editor.editor_background = Some(color(p.editor));
        editor.editor_gutter_background = Some(color(p.editor));
        editor.editor_foreground = Some(color(p.text));
        editor.editor_active_line = Some(color(p.surface));
        editor.editor_line_number = Some(color(p.secondary));
        editor.editor_active_line_number = Some(color(p.text));
    }
    Rc::new(config)
}

pub fn apply_system_theme(window: &mut Window, cx: &mut App) {
    Theme::update(cx, |theme| {
        if theme.light_theme.name.as_ref() != "Oxide Light" {
            theme.light_theme = configure(&theme.light_theme, ThemeMode::Light);
            theme.dark_theme = configure(&theme.dark_theme, ThemeMode::Dark);
        }
    });
    Theme::sync_system_appearance(Some(window), cx);
}

pub fn set_theme(dark: bool, window: &mut Window, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, Some(window), cx);
}

pub fn editor_surface(cx: &App) -> Hsla {
    color(palette(cx.theme().is_dark()).editor)
}

pub fn method_color(method: &str, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    let p = palette(dark);
    let value = match method {
        "GET" => p.success,
        "POST" => p.warning,
        "PUT" => p.info,
        "PATCH" if dark => "#CEAAF0",
        "PATCH" => "#6D438C",
        "DELETE" => p.danger,
        "HEAD" | "OPTIONS" if dark => "#87C7CC",
        "HEAD" | "OPTIONS" => "#286771",
        _ => p.secondary,
    };
    color(value)
}

pub fn status_color(status: u16, cx: &App) -> Hsla {
    let p = palette(cx.theme().is_dark());
    color(match status {
        200..=299 => p.success,
        300..=399 => p.info,
        400..=499 => p.warning,
        _ => p.danger,
    })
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

pub fn method_label(method: &str, cx: &App) -> Div {
    div()
        .flex_none()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(method_color(method, cx))
        .child(method.to_owned())
}
