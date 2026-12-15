//! Oxide API desktop application.

// `HttpError` is large by design (hints, error chain); it only travels on the failure path.
#![allow(clippy::result_large_err)]

// gpui's derive macros refer to `gpui::...`; route them through the Kit.
extern crate gpui_kit as gpui;

mod auth_editor;
mod command_palette;
mod commands;
mod dialogs;
mod json_tree_view;
mod large_text;
mod request_panel;
mod request_tab;
mod response_panel;
mod sidebar;
mod style;
mod workspace;

use std::sync::Arc;
use std::time::Instant;

use gpui_kit::*;

actions!(
    oxide,
    [
        SendRequest,
        CancelRequest,
        ToggleTheme,
        FocusUrl,
        SaveRequest,
        NewTab,
        CloseTab,
        Quit,
        NextTab,
        PrevTab,
        ReopenClosedTab,
        DuplicateTab,
        FocusFilter,
        ToggleSidebar,
        ToggleLayout,
        CopyResponseBody,
        ShowShortcuts,
        FilterUp,
        FilterDown,
        // Command palette and the commands only it (or a shortcut) reaches.
        OpenPalette,
        OpenCommands,
        SwitchEnvironment,
        SaveRequestAs,
        Import,
        CopyAsCurl,
        EditEnvironments,
        ExportAll,
        NewCollection,
        ClearHistory
    ]
);

/// Activates the tab at this index (Ctrl+1…9; 8 means the last tab).
#[derive(Clone, PartialEq, Action)]
#[action(namespace = oxide, no_json)]
pub struct ActivateTab(pub usize);

/// Shows a section of the request editor (Alt+1…7).
#[derive(Clone, PartialEq, Action)]
#[action(namespace = oxide, no_json)]
pub struct ShowRequestSection(pub usize);

/// Shows a response tab: 0 Body, 1 Headers, 2 Timing.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = oxide, no_json)]
pub struct ShowResponseTab(pub usize);

/// Every shortcut, for the overview dialog (Ctrl+/). Keys are spelled for this platform.
pub fn shortcut_list() -> Vec<(&'static str, &'static str, String)> {
    let m = |k: &str| {
        if cfg!(target_os = "macos") {
            k.replace("Mod+", "⌘")
                .replace("Shift+", "⇧")
                .replace("Alt+", "⌥")
        } else {
            k.replace("Mod+", "Ctrl+")
        }
    };
    vec![
        ("Request", "Send request", m("Mod+Enter")),
        ("Request", "Cancel request", "Esc".into()),
        ("Request", "Focus URL", m("Mod+L")),
        ("Request", "Save request", m("Mod+S")),
        ("Request", "Save request as…", m("Mod+Shift+S")),
        ("Request", "Copy as cURL", m("Mod+Alt+C")),
        (
            "Request",
            "Params, Headers, Body, Auth, Settings, Docs, Examples",
            m("Alt+1 … Alt+7"),
        ),
        (
            "Response",
            "Body, Headers, Timing",
            m("Alt+Shift+B / H / T"),
        ),
        ("Response", "Copy response body", m("Mod+Shift+C")),
        ("Response", "Search in response (when focused)", m("Mod+F")),
        ("Tabs", "New tab", m("Mod+T")),
        ("Tabs", "Close tab", m("Mod+W")),
        ("Tabs", "Reopen closed tab", m("Mod+Shift+T")),
        ("Tabs", "Duplicate tab", m("Mod+D")),
        (
            "Tabs",
            "Next / previous tab",
            "Ctrl+Tab / Ctrl+Shift+Tab".into(),
        ),
        ("Tabs", "Go to tab 1…8 / last tab", m("Mod+1 … Mod+9")),
        ("Navigation", "Find request (filter, ↑↓, Enter)", m("Mod+P")),
        ("Navigation", "Show or hide sidebar", m("Mod+B")),
        ("Navigation", "Side by side / stacked layout", m("Mod+\\")),
        ("Navigation", "Keyboard shortcuts", m("Mod+/")),
        (
            "Palette",
            "Command palette: tabs, requests, history, commands",
            m("Mod+K"),
        ),
        (
            "Palette",
            "Commands only (or type > in the palette)",
            m("Mod+Shift+P"),
        ),
        ("Palette", "Switch environment", m("Mod+E")),
        ("Palette", "Import Postman file or cURL", m("Mod+O")),
    ]
}

/// Process-wide services handed to views. No globals beyond this.
#[derive(Clone)]
pub struct Services {
    pub runtime: tokio::runtime::Handle,
    pub engine: Arc<oxide_http::HttpEngine>,
    /// OAuth 2.0 access tokens (memory only), shared by all tabs.
    pub tokens: Arc<oxide_http::TokenCache>,
    /// Where collections, environments and history live (`OXIDE_DATA_DIR` overrides).
    pub data_dir: Option<std::path::PathBuf>,
}

fn main() {
    let started = Instant::now();
    init_logging();

    // Network I/O runs on a small dedicated tokio runtime; the UI thread only
    // receives finished results. Two workers are plenty for an API client.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("oxide-net")
        .enable_all()
        .build()
        .expect("failed to start network runtime");
    let services = Services {
        runtime: runtime.handle().clone(),
        engine: Arc::new(oxide_http::HttpEngine::new(
            oxide_http::EngineConfig::default(),
        )),
        tokens: Arc::new(oxide_http::TokenCache::new()),
        data_dir: oxide_storage::default_data_dir(),
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(800.)), cx)),
                window_min_size: Some(size(px(720.), px(480.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Oxide API".into()),
                    ..Default::default()
                }),
                app_id: Some("dev.oxide.api".into()),
                ..Default::default()
            };
            let services = services.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                style::apply_system_theme(window, cx);
                let view = cx.new(|cx| workspace::Workspace::new(services, window, cx));
                // Startup measurement hook for benchmarks (see docs/PERFORMANCE.md).
                if std::env::var_os("OXIDE_STARTUP_PROBE").is_some() {
                    let t = started.elapsed();
                    window.on_next_frame(move |_, cx| {
                        eprintln!(
                            "oxide-startup: window_created_ms={} first_frame_ms={}",
                            t.as_millis(),
                            started.elapsed().as_millis()
                        );
                        if std::env::var_os("OXIDE_STARTUP_EXIT").is_some() {
                            cx.quit();
                        }
                    });
                }
                view
            })
            .detach_and_log_err(cx);
        });
    drop(runtime);
}

fn bind_keys(cx: &mut App) {
    let send = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    let url = if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    };
    // `cmd` on macOS, `ctrl` elsewhere.
    macro_rules! key {
        ($k:literal) => {
            if cfg!(target_os = "macos") {
                concat!("cmd-", $k)
            } else {
                concat!("ctrl-", $k)
            }
        };
    }
    cx.bind_keys([
        KeyBinding::new(send, SendRequest, None),
        KeyBinding::new("escape", CancelRequest, Some("Workspace")),
        KeyBinding::new(url, FocusUrl, None),
        KeyBinding::new(key!("s"), SaveRequest, None),
        KeyBinding::new(key!("t"), NewTab, None),
        KeyBinding::new(key!("w"), CloseTab, None),
        KeyBinding::new(key!("q"), Quit, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-pagedown", NextTab, None),
        KeyBinding::new("ctrl-pageup", PrevTab, None),
        KeyBinding::new(key!("shift-t"), ReopenClosedTab, None),
        KeyBinding::new(key!("d"), DuplicateTab, None),
        KeyBinding::new(key!("p"), FocusFilter, None),
        KeyBinding::new(key!("b"), ToggleSidebar, None),
        KeyBinding::new(key!("\\"), ToggleLayout, None),
        KeyBinding::new(key!("shift-c"), CopyResponseBody, None),
        KeyBinding::new(key!("/"), ShowShortcuts, None),
        KeyBinding::new("alt-shift-b", ShowResponseTab(0), None),
        KeyBinding::new("alt-shift-h", ShowResponseTab(1), None),
        KeyBinding::new("alt-shift-t", ShowResponseTab(2), None),
        // Arrow keys move the selection in the sidebar while the filter is focused.
        KeyBinding::new("up", FilterUp, Some("SidebarFilter > Input")),
        KeyBinding::new("down", FilterDown, Some("SidebarFilter > Input")),
        KeyBinding::new(key!("k"), OpenPalette, None),
        KeyBinding::new(key!("shift-p"), OpenCommands, None),
        KeyBinding::new(key!("e"), SwitchEnvironment, None),
        KeyBinding::new(key!("shift-s"), SaveRequestAs, None),
        KeyBinding::new(key!("o"), Import, None),
        KeyBinding::new(key!("alt-c"), CopyAsCurl, None),
    ]);
    let tabs = [
        key!("1"),
        key!("2"),
        key!("3"),
        key!("4"),
        key!("5"),
        key!("6"),
        key!("7"),
        key!("8"),
        key!("9"),
    ];
    let sections = [
        "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7",
    ];
    cx.bind_keys(
        tabs.iter()
            .enumerate()
            .map(|(ix, k)| KeyBinding::new(k, ActivateTab(ix), None)),
    );
    cx.bind_keys(
        sections
            .iter()
            .enumerate()
            .map(|(ix, k)| KeyBinding::new(k, ShowRequestSection(ix), None)),
    );
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    // Logs never contain request headers or bodies; see docs/ARCHITECTURE.md.
    let filter = EnvFilter::try_from_env("OXIDE_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
