//! The command register: every user-facing command, described once.
//!
//! The command palette lists these, and anything else that shows commands
//! (a shortcut overview, menus) should read from here too, so no list can go
//! stale. Shortcuts are not stored here: they live in the keymap
//! (`bind_keys` in `main.rs`) and are looked up from the action at render
//! time.

use gpui_kit::Action;

use crate::*;

/// One command: what the user reads and searches, and the action it runs.
pub struct CommandSpec {
    pub label: &'static str,
    /// Extra words the search matches, besides the label.
    pub keywords: &'static [&'static str],
    pub action: fn() -> Box<dyn Action>,
}

macro_rules! command {
    ($label:literal, [$($kw:literal),*], $action:expr) => {
        CommandSpec {
            label: $label,
            keywords: &[$($kw),*],
            action: || Box::new($action),
        }
    };
}

/// All commands, in the order the palette shows them without a query.
pub fn all() -> Vec<CommandSpec> {
    vec![
        command!("Send request", ["run", "execute", "go"], SendRequest),
        command!("Cancel request", ["stop", "abort"], CancelRequest),
        command!("New request tab", ["tab", "create", "open"], NewTab),
        command!("Close tab", ["tab"], CloseTab),
        command!(
            "Reopen closed tab",
            ["undo", "restore", "tab"],
            ReopenClosedTab
        ),
        command!("Duplicate tab", ["copy", "clone", "tab"], DuplicateTab),
        command!("Next tab", ["switch", "tab"], NextTab),
        command!("Previous tab", ["switch", "tab"], PrevTab),
        command!("Save request", ["store", "persist"], SaveRequest),
        command!(
            "Save request as…",
            ["copy", "duplicate", "collection"],
            SaveRequestAs
        ),
        command!("Focus URL bar", ["address", "location"], FocusUrl),
        command!(
            "Copy as cURL",
            ["curl", "clipboard", "export", "shell"],
            CopyAsCurl
        ),
        command!(
            "Switch environment…",
            ["env", "variables", "select"],
            SwitchEnvironment
        ),
        command!(
            "Edit environments…",
            ["env", "variables", "secrets"],
            EditEnvironments
        ),
        command!("New collection…", ["create", "folder"], NewCollection),
        command!("Import…", ["postman", "curl", "open", "file"], Import),
        command!("Export all…", ["postman", "backup", "folder"], ExportAll),
        command!(
            "Toggle request/response layout",
            ["stacked", "side by side", "vertical", "split"],
            ToggleLayout
        ),
        command!(
            "Toggle light/dark theme",
            ["appearance", "color", "mode"],
            ToggleTheme
        ),
        command!("Clear history…", ["delete", "remove"], ClearHistory),
        command!(
            "Keyboard shortcuts",
            ["help", "keys", "bindings", "cheatsheet"],
            ShowShortcuts
        ),
        command!("Quit Oxide API", ["exit", "close"], Quit),
    ]
}
