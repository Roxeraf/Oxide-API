//! The main window: toolbar, sidebar, request tabs.
//!
//! The workspace owns the user's library (collections, environments,
//! history). Disk and credential-store work runs on the background executor;
//! the UI thread only applies results.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    notification::Notification,
    resizable::{h_resizable, resizable_panel},
    select::{Select, SelectEvent, SelectState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::{Collection, Environment, Example, Item, SavedRequest};
use oxide_core::{Auth, RequestSpec, Variables};
use oxide_storage::{FileStore, History, HistoryEntry, HistoryLimits, KeyringStore, SecretStore};

use crate::command_palette::{self, Mode as PaletteMode, Target as PaletteTarget};
use crate::request_tab::{Origin, RequestTab, TabEvent};
use crate::{
    ActivateTab, CancelRequest, ClearHistory, CloseTab, CopyAsCurl, CopyResponseBody, DuplicateTab,
    EditEnvironments, ExportAll, FilterDown, FilterUp, FocusFilter, FocusUrl, Import,
    NewCollection, NewTab, NextTab, OpenCommands, OpenPalette, PrevTab, Quit, ReopenClosedTab,
    SaveRequest, SaveRequestAs, SendRequest, Services, ShowRequestSection, ShowResponseTab,
    ShowShortcuts, SwitchEnvironment, ToggleLayout, ToggleSidebar, ToggleTheme, style,
};

pub const NO_ENVIRONMENT: &str = "No environment";

/// Where "Save" puts a new request.
pub enum Destination {
    Existing(String),
    /// A new collection with this name.
    New(String),
}
const HISTORY_SHOWN: u32 = 300;
/// How many closed tabs Ctrl+Shift+T can bring back.
const CLOSED_KEPT: usize = 20;

/// A closed tab, kept so it can be reopened.
struct ClosedTab {
    name: SharedString,
    spec: RequestSpec,
    origin: Option<Origin>,
    dirty: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarMode {
    Collections,
    History,
}

pub struct Workspace {
    pub(crate) services: Services,
    focus: FocusHandle,
    pub(crate) tabs: Vec<Entity<RequestTab>>,
    pub(crate) active: usize,
    vertical: bool,
    theme: Option<oxide_storage::ThemeChoice>,
    pub(crate) collections: Vec<Collection>,
    pub(crate) environments: Vec<Environment>,
    pub(crate) active_env: Option<String>,
    env_select: Entity<SelectState<Vec<SharedString>>>,
    pub(crate) files: Option<Arc<FileStore>>,
    pub(crate) history: Option<Arc<History>>,
    pub(crate) history_items: Vec<HistoryEntry>,
    pub(crate) sidebar_mode: SidebarMode,
    /// Files from outside are being dragged over the window.
    file_drag: bool,
    pub(crate) filter: Entity<InputState>,
    pub(crate) collapsed: HashSet<String>,
    pub(crate) sidebar_rows: Vec<crate::sidebar::Row>,
    pub(crate) sidebar_scroll: UniformListScrollHandle,
    /// Row picked with the arrow keys while the filter has focus; `None`
    /// means the first request that matches.
    pub(crate) sidebar_cursor: Option<usize>,
    sidebar_visible: bool,
    closed: Vec<ClosedTab>,
    /// Tab under the mouse, which shows its close button.
    hovered_tab: Option<usize>,
    /// Why secrets cannot be saved, if the OS credential store is unavailable.
    pub(crate) store_warning: Option<String>,
    loading: bool,
    _subscriptions: Vec<Subscription>,
}

/// Everything read from disk at startup.
struct Loaded {
    files: Arc<FileStore>,
    history: Option<Arc<History>>,
    collections: Vec<Collection>,
    environments: Vec<Environment>,
    history_items: Vec<HistoryEntry>,
    notes: Vec<String>,
    store_warning: Option<String>,
    settings: oxide_storage::Settings,
}

fn load_library(dir: PathBuf) -> Loaded {
    let mut notes = Vec::new();
    let (secrets, store_warning): (Arc<dyn SecretStore>, _) = match KeyringStore::open() {
        Ok(s) => (Arc::new(s), None),
        Err(e) => {
            let reason = match e {
                oxide_storage::SecretError::Unavailable(r) => r,
                other => other.to_string(),
            };
            (
                Arc::new(oxide_storage::UnavailableStore(reason.clone())),
                Some(reason),
            )
        }
    };
    let files = Arc::new(FileStore::new(&dir, secrets));
    let (collections, n1) = files.load_collections();
    let (environments, n2) = files.load_environments();
    notes.extend(
        n1.into_iter()
            .chain(n2)
            .map(|n| format!("{}: {}", n.location, n.message)),
    );
    let history = match std::fs::create_dir_all(&dir)
        .map_err(|e| e.to_string())
        .and_then(|()| {
            History::open(&dir.join("history.sqlite3"), HistoryLimits::default())
                .map_err(|e| e.to_string())
        }) {
        Ok(h) => Some(Arc::new(h)),
        Err(e) => {
            notes.push(format!("History is off: {e}"));
            None
        }
    };
    let history_items = history
        .as_ref()
        .and_then(|h| h.list(HISTORY_SHOWN, None).ok())
        .unwrap_or_default();
    let settings = oxide_storage::Settings::load(&dir);
    Loaded {
        settings,
        files,
        history,
        collections,
        environments,
        history_items,
        notes,
        store_warning,
    }
}

impl Workspace {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let env_select = cx.new(|cx| {
            SelectState::new(
                vec![SharedString::from(NO_ENVIRONMENT)],
                Some(IndexPath::new(0)),
                window,
                cx,
            )
        });
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        let subscriptions = vec![
            cx.subscribe_in(
                &env_select,
                window,
                |this, _, ev: &SelectEvent<Vec<SharedString>>, _, cx| {
                    let SelectEvent::Confirm(Some(name)) = ev else {
                        return;
                    };
                    this.active_env = this
                        .environments
                        .iter()
                        .find(|e| e.name == name.as_ref())
                        .map(|e| e.id.clone());
                    this.save_settings(cx);
                    cx.notify();
                },
            ),
            cx.observe(&filter, |_, _, cx| cx.notify()),
            cx.subscribe_in(&filter, window, |this, _, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::Change => {
                        // A new filter starts the selection at the first match.
                        this.sidebar_cursor = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.open_sidebar_cursor(window, cx),
                    _ => {}
                }
            }),
        ];

        let mut this = Self {
            services,
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            vertical: false,
            theme: None,
            collections: Vec::new(),
            environments: Vec::new(),
            active_env: None,
            env_select,
            files: None,
            history: None,
            history_items: Vec::new(),
            sidebar_mode: SidebarMode::Collections,
            file_drag: false,
            filter,
            collapsed: HashSet::new(),
            sidebar_rows: Vec::new(),
            sidebar_scroll: UniformListScrollHandle::new(),
            sidebar_cursor: None,
            sidebar_visible: true,
            closed: Vec::new(),
            hovered_tab: None,
            store_warning: None,
            loading: true,
            _subscriptions: subscriptions,
        };
        this.new_tab(window, cx);
        if let Some(tab) = this.tabs.first() {
            RequestTab::focus_url(tab, window, cx);
        }
        // Closing the window with unsaved tabs asks first (single-window app,
        // so closing the window quits).
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| !this.confirm_quit(window, cx))
                .unwrap_or(true)
        });

        match this.services.data_dir.clone() {
            Some(dir) => {
                let task = cx.background_spawn(async move { load_library(dir) });
                cx.spawn_in(window, async move |this, cx| {
                    let loaded = task.await;
                    this.update_in(cx, |this, window, cx| this.apply_loaded(loaded, window, cx))
                        .ok();
                })
                .detach();
            }
            None => {
                this.loading = false;
                this.store_warning = Some("no data directory on this system".into());
            }
        }
        this
    }

    fn apply_loaded(&mut self, loaded: Loaded, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = false;
        self.files = Some(loaded.files);
        self.history = loaded.history;
        self.collections = loaded.collections;
        self.environments = loaded.environments;
        self.history_items = loaded.history_items;
        if let Some(why) = &loaded.store_warning {
            tracing::warn!(reason = %why, "OS credential store unavailable; secrets will not be saved");
        }
        self.store_warning = loaded.store_warning;
        self.active_env = loaded.settings.active_environment;
        if loaded.settings.stacked_layout {
            self.set_vertical(true, cx);
        }
        self.theme = loaded.settings.theme;
        if let Some(choice) = self.theme {
            style::set_theme(choice == oxide_storage::ThemeChoice::Dark, window, cx);
        }
        self.refresh_env_select(window, cx);
        if !loaded.notes.is_empty() {
            self.notify_lines(
                "Some files could not be read completely",
                &loaded.notes,
                window,
                cx,
            );
        }
        cx.notify();
    }

    // ---- notifications ----

    pub(crate) fn notify_lines(
        &self,
        title: &str,
        lines: &[String],
        window: &mut Window,
        cx: &mut App,
    ) {
        const SHOWN: usize = 6;
        let mut text = lines
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if lines.len() > SHOWN {
            text.push_str(&format!("\n… and {} more", lines.len() - SHOWN));
        }
        window.push_notification(
            Notification::warning(text)
                .title(title.to_string())
                .autohide(false),
            cx,
        );
    }

    pub(crate) fn toast(
        &self,
        message: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.push_notification(Notification::info(message), cx);
    }

    // ---- tabs ----

    pub(crate) fn new_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RequestTab> {
        let services = self.services.clone();
        let vertical = self.vertical;
        let tab = cx.new(|cx| {
            let mut t = RequestTab::new(services, window, cx);
            t.set_vertical(vertical, cx);
            t
        });
        {
            let ws = cx.entity().downgrade();
            let weak_tab = tab.downgrade();
            let vars: crate::auth_editor::VarsFn = std::rc::Rc::new(move |cx: &App| {
                let origin = weak_tab.upgrade().and_then(|t| t.read(cx).origin.clone());
                ws.upgrade()
                    .map(|w| w.read(cx).variables_for(origin.as_ref()))
                    .unwrap_or_default()
            });
            tab.update(cx, |t, cx| t.set_vars(vars, cx));
        }
        let sub = cx.subscribe_in(
            &tab,
            window,
            |this, tab, ev: &TabEvent, window, cx| match ev {
                TabEvent::SaveExample(example) => {
                    this.save_example(tab, (**example).clone(), window, cx)
                }
                TabEvent::Submit => {
                    if let Some(ix) = this.tabs.iter().position(|t| t == tab) {
                        this.send_tab(ix, window, cx);
                    }
                }
                TabEvent::Changed => cx.notify(),
                TabEvent::Finished {
                    spec,
                    outcome,
                    origin,
                } => this.record_history((**spec).clone(), outcome.clone(), origin.clone(), cx),
            },
        );
        self._subscriptions.push(sub);
        self.tabs.push(tab.clone());
        self.active = self.tabs.len() - 1;
        cx.notify();
        tab
    }

    pub(crate) fn active_tab(&self) -> Option<&Entity<RequestTab>> {
        self.tabs.get(self.active)
    }

    pub(crate) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.active = ix;
            let tab = self.tabs[ix].clone();
            RequestTab::focus_url(&tab, window, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        if tab.read(cx).dirty {
            let name = tab.read(cx).name.clone();
            let tab = tab.clone();
            let this = cx.entity().downgrade();
            crate::dialogs::confirm(
                window,
                cx,
                format!("Close \"{name}\" without saving?"),
                "Your changes to this request will be lost.".into(),
                "Close without saving",
                move |window, cx| {
                    this.update(cx, |this, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| *t == tab) {
                            this.remove_tab(ix, window, cx);
                        }
                    })
                    .ok();
                },
            );
        } else {
            self.remove_tab(ix, window, cx);
        }
    }

    /// Quits, or asks first when tabs have unsaved changes. Returns whether a
    /// confirmation was opened (and quitting is therefore deferred).
    fn confirm_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| t.read(cx).dirty)
            .map(|t| t.read(cx).name.to_string())
            .collect();
        if unsaved.is_empty() {
            return false;
        }
        let (title, detail) = match unsaved.len() {
            1 => (
                format!("Quit without saving \"{}\"?", unsaved[0]),
                "Your changes to this request will be lost.".to_string(),
            ),
            n => (
                format!("Quit without saving {n} requests?"),
                format!("Changes will be lost in: {}", unsaved.join(", ")),
            ),
        };
        crate::dialogs::confirm(window, cx, title, detail, "Quit without saving", |_, cx| {
            cx.quit()
        });
        true
    }

    fn remove_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(ix);
        tab.update(cx, |t, cx| t.cancel(cx));
        {
            let t = tab.read(cx);
            // Untouched empty tabs are not worth reopening.
            if let Ok(spec) = t.spec(cx)
                && (t.origin.is_some() || t.dirty || !spec.url.is_empty())
            {
                self.closed.push(ClosedTab {
                    name: t.name.clone(),
                    spec,
                    origin: t.origin.clone(),
                    dirty: t.dirty,
                });
                if self.closed.len() > CLOSED_KEPT {
                    self.closed.remove(0);
                }
            }
        }
        if self.tabs.is_empty() {
            self.new_tab(window, cx);
        }
        if self.active >= self.tabs.len() || self.active > ix {
            self.active = self.active.saturating_sub(1).min(self.tabs.len() - 1);
        }
        self.activate(self.active, window, cx);
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab, wrapping around.
    fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n > 1 {
            let ix = if forward {
                (self.active + 1) % n
            } else {
                (self.active + n - 1) % n
            };
            self.activate(ix, window, cx);
        }
    }

    /// Ctrl+Shift+T: brings back the most recently closed tab.
    fn reopen_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(closed) = self.closed.pop() else {
            self.toast("No closed tabs to reopen", window, cx);
            return;
        };
        // A saved request that is open again is just focused.
        if let Some(o) = &closed.origin
            && let Some(ix) = self
                .tabs
                .iter()
                .position(|t| t.read(cx).origin.as_ref() == Some(o))
        {
            self.activate(ix, window, cx);
            return;
        }
        let tab = self.new_tab(window, cx);
        tab.update(cx, |t, cx| {
            t.load(
                &closed.name,
                &closed.spec,
                closed.origin.clone(),
                window,
                cx,
            );
            if closed.dirty {
                t.mark_dirty(cx);
            }
        });
        self.refresh_tab_context(&tab, cx);
        self.activate(self.tabs.len() - 1, window, cx);
    }

    /// Ctrl+D: opens an unsaved copy of the active tab's request.
    fn duplicate_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        let spec = match tab.read(cx).spec(cx) {
            Ok(s) => s,
            Err(e) => {
                tab.update(cx, |t, cx| t.show_validation(Some(e), cx));
                return;
            }
        };
        let t = tab.read(cx);
        // An unsaved tab stays "Untitled" so the strip keeps showing its URL path.
        let name = if t.origin.is_none() && t.name.as_ref() == "Untitled" {
            "Untitled".to_string()
        } else {
            format!("{} (copy)", t.name)
        };
        let copy = self.new_tab(window, cx);
        copy.update(cx, |t, cx| {
            t.load(&name, &spec, None, window, cx);
            t.mark_dirty(cx);
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    // ---- sidebar keyboard navigation ----

    /// Ctrl+P: shows the sidebar and puts the cursor into the filter.
    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = true;
        self.sidebar_cursor = None;
        self.filter.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
        cx.notify();
    }

    fn move_sidebar_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let n = self.sidebar_rows.len();
        if n == 0 {
            return;
        }
        let ix = match (self.sidebar_cursor, down) {
            (None, _) => self.effective_sidebar_cursor().unwrap_or(0),
            (Some(i), true) => (i + 1).min(n - 1),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.sidebar_cursor = Some(ix);
        self.sidebar_scroll.scroll_to_item(ix, ScrollStrategy::Top);
        cx.notify();
    }

    /// The selected row: the one picked with the arrows, else the first request.
    pub(crate) fn effective_sidebar_cursor(&self) -> Option<usize> {
        match self.sidebar_cursor {
            Some(ix) if ix < self.sidebar_rows.len() => Some(ix),
            _ => self.sidebar_rows.iter().position(|r| r.is_openable()),
        }
    }

    /// Enter in the filter: opens the selected request, or toggles the selected folder.
    fn open_sidebar_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self
            .effective_sidebar_cursor()
            .and_then(|ix| self.sidebar_rows.get(ix).cloned())
        else {
            return;
        };
        if row.is_openable() {
            self.sidebar_cursor = None;
            self.row_clicked(&row.kind, window, cx);
            if let Some(tab) = self.active_tab() {
                RequestTab::focus_url(tab, window, cx);
            }
        } else {
            self.row_clicked(&row.kind, window, cx);
        }
    }

    /// Opens a request in a tab: focuses its tab if already open, reuses an
    /// empty untouched tab, or opens a new one.
    pub(crate) fn open_request(
        &mut self,
        name: &str,
        spec: &RequestSpec,
        origin: Option<Origin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(o) = &origin
            && let Some(ix) = self
                .tabs
                .iter()
                .position(|t| t.read(cx).origin.as_ref() == Some(o))
        {
            self.activate(ix, window, cx);
            return;
        }
        let reusable = self.active_tab().filter(|t| {
            let t = t.read(cx);
            t.origin.is_none()
                && !t.dirty
                && !t.is_running()
                && t.spec(cx).is_ok_and(|s| s.url.is_empty())
        });
        let tab = match reusable {
            Some(t) => t.clone(),
            None => self.new_tab(window, cx),
        };
        tab.update(cx, |t, cx| t.load(name, spec, origin, window, cx));
        self.refresh_tab_context(&tab, cx);
        self.active = self.tabs.iter().position(|t| *t == tab).unwrap_or(0);
        cx.notify();
    }

    /// Gives a tab its saved request's examples and the auth it inherits.
    pub(crate) fn refresh_tab_context(&self, tab: &Entity<RequestTab>, cx: &mut Context<Self>) {
        let origin = tab.read(cx).origin.clone();
        let found = origin.as_ref().and_then(|o| {
            let c = self.collections.iter().find(|c| c.id == o.collection_id)?;
            let path = c.find_request(&o.request_id)?;
            let parent = &path[..path.len().saturating_sub(1)];
            let examples = match c.item(&path) {
                Some(Item::Request(r)) => r.examples.clone(),
                _ => Vec::new(),
            };
            Some((
                examples,
                c.inherited_auth(parent),
                c.inherited_auth_source(parent),
            ))
        });
        tab.update(cx, |t, cx| match found {
            Some((examples, auth, source)) => t.set_context(examples, auth, Some(source), cx),
            None => t.set_context(Vec::new(), Auth::None, None, cx),
        });
    }

    /// After collection or folder settings changed: refreshes every open tab.
    pub(crate) fn refresh_all_tab_contexts(&self, cx: &mut Context<Self>) {
        for tab in self.tabs.clone() {
            self.refresh_tab_context(&tab, cx);
        }
    }

    // ---- sending and history ----

    /// Variables for a tab: its collection's, overridden by the active environment's.
    pub(crate) fn variables_for(&self, origin: Option<&Origin>) -> Variables {
        let collection =
            origin.and_then(|o| self.collections.iter().find(|c| c.id == o.collection_id));
        oxide_core::collection::layered_variables(collection, self.active_environment())
    }

    pub(crate) fn active_environment(&self) -> Option<&Environment> {
        let id = self.active_env.as_ref()?;
        self.environments.iter().find(|e| &e.id == id)
    }

    fn send_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix).cloned() else {
            return;
        };
        let vars = self.variables_for(tab.read(cx).origin.as_ref());
        tab.update(cx, |t, cx| t.send(vars, window, cx));
    }

    pub(crate) fn set_collection_variables(
        &mut self,
        cid: &str,
        vars: Vec<oxide_core::collection::EnvVar>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(c) = self.collection_mut(cid) {
            c.variables = vars;
            self.persist_collection(cid, window, cx);
            cx.notify();
        }
    }

    fn record_history(
        &mut self,
        spec: RequestSpec,
        outcome: oxide_storage::Outcome,
        origin: Option<Origin>,
        cx: &mut Context<Self>,
    ) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let env = self.active_environment().map(|e| e.name.clone());
        let task = cx.background_spawn(async move {
            let request_id = origin.map(|o| o.request_id);
            if let Err(e) = history.record(&spec, env.as_deref(), request_id.as_deref(), outcome) {
                tracing::warn!(error = %e, "history entry not recorded");
            }
            history.list(HISTORY_SHOWN, None).unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let items = task.await;
            this.update(cx, |this, cx| {
                this.history_items = items;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn delete_history(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let task = cx.background_spawn(async move {
            let _ = match id {
                Some(id) => history.delete(id),
                None => history.clear(),
            };
            history.list(HISTORY_SHOWN, None).unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let items = task.await;
            this.update(cx, |this, cx| {
                this.history_items = items;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- collections ----

    pub(crate) fn collection_mut(&mut self, id: &str) -> Option<&mut Collection> {
        self.collections.iter_mut().find(|c| c.id == id)
    }

    /// Writes a collection in the background; reports secrets that could not be stored.
    pub(crate) fn persist_collection(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(files), Some(c)) = (
            self.files.clone(),
            self.collections.iter().find(|c| c.id == id).cloned(),
        ) else {
            return;
        };
        let task = cx.background_spawn(async move { files.save_collection(&c) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(notes) if notes.is_empty() => {}
                Ok(notes) => {
                    let lines: Vec<String> = notes
                        .iter()
                        .map(|n| format!("{}: {}", n.location, n.message))
                        .collect();
                    this.notify_lines("Saved without some secrets", &lines, window, cx);
                }
                Err(e) => {
                    this.notify_lines("Could not save collection", &[e.to_string()], window, cx)
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn forget_request_secrets(&self, ids: Vec<String>, cx: &mut Context<Self>) {
        if let Some(files) = self.files.clone() {
            cx.background_spawn(async move {
                for id in ids {
                    files.forget_request_secrets(&id);
                }
            })
            .detach();
        }
    }

    pub(crate) fn delete_collection_files(&self, c: Collection, cx: &mut Context<Self>) {
        if let Some(files) = self.files.clone() {
            cx.background_spawn(async move {
                if let Err(e) = files.delete_collection(&c) {
                    tracing::warn!(error = %e, "collection not deleted");
                }
            })
            .detach();
        }
    }

    pub(crate) fn add_collection(
        &mut self,
        c: Collection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = c.id.clone();
        self.collections.push(c);
        self.collections.sort_by_key(|c| c.name.to_lowercase());
        self.sidebar_mode = SidebarMode::Collections;
        self.persist_collection(&id, window, cx);
        cx.notify();
    }

    /// Ctrl+S: updates the saved request, or asks where to save a new one.
    pub(crate) fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        let spec = match tab.read(cx).spec(cx) {
            Ok(s) => s,
            Err(e) => {
                tab.update(cx, |t, cx| t.show_validation(Some(e), cx));
                return;
            }
        };
        let origin = tab.read(cx).origin.clone();
        if let Some(o) = origin
            && let Some(c) = self.collection_mut(&o.collection_id)
            && let Some(r) = c.request_mut(&o.request_id)
        {
            r.spec = spec;
            let name = r.name.clone();
            self.persist_collection(&o.collection_id, window, cx);
            tab.update(cx, |t, cx| t.mark_saved(&name, o, cx));
            cx.notify();
            return;
        }
        crate::dialogs::save_request(self, tab, spec, window, cx);
    }

    /// Adds a new request to a collection (root) and binds the tab to it.
    pub(crate) fn save_new_request(
        &mut self,
        tab: Entity<RequestTab>,
        spec: RequestSpec,
        name: String,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let collection_id = match destination {
            Destination::Existing(id) if self.collections.iter().any(|c| c.id == id) => id,
            Destination::Existing(_) | Destination::New(_) => {
                let new_name = match destination {
                    Destination::New(n) if !n.trim().is_empty() => n,
                    _ => "My Collection".into(),
                };
                let c = Collection::new(new_name);
                let id = c.id.clone();
                self.collections.push(c);
                self.collections.sort_by_key(|c| c.name.to_lowercase());
                id
            }
        };
        let request = SavedRequest::new(name.clone(), spec);
        let origin = Origin {
            collection_id: collection_id.clone(),
            request_id: request.id.clone(),
        };
        if let Some(c) = self.collection_mut(&collection_id) {
            c.items.push(Item::Request(request));
        }
        self.collapsed.remove(&collection_id);
        self.sidebar_mode = SidebarMode::Collections;
        self.persist_collection(&collection_id, window, cx);
        tab.update(cx, |t, cx| t.mark_saved(&name, origin, cx));
        cx.notify();
    }

    fn save_example(
        &mut self,
        tab: &Entity<RequestTab>,
        example: Example,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(o) = tab.read(cx).origin.clone() else {
            window.push_notification(
                Notification::info("Save the request to a collection first, then save examples."),
                cx,
            );
            return;
        };
        let Some(r) = self
            .collection_mut(&o.collection_id)
            .and_then(|c| c.request_mut(&o.request_id))
        else {
            return;
        };
        r.examples.push(example);
        let n = r.examples.len();
        self.persist_collection(&o.collection_id, window, cx);
        self.refresh_tab_context(tab, cx);
        window.push_notification(Notification::info(format!("Saved as example {n}")), cx);
        cx.notify();
    }

    // ---- environments ----

    pub(crate) fn refresh_env_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .active_env
            .as_ref()
            .is_some_and(|id| !self.environments.iter().any(|e| &e.id == id))
        {
            self.active_env = None;
        }
        let mut items = vec![SharedString::from(NO_ENVIRONMENT)];
        items.extend(
            self.environments
                .iter()
                .map(|e| SharedString::from(e.name.clone())),
        );
        let selected: SharedString = self
            .active_environment()
            .map(|e| e.name.clone().into())
            .unwrap_or_else(|| NO_ENVIRONMENT.into());
        self.env_select.update(cx, |s, cx| {
            s.set_items(items, window, cx);
            s.set_selected_value(&selected, window, cx);
        });
    }

    /// Replaces the environments after editing and writes the changes.
    pub(crate) fn apply_environments(
        &mut self,
        envs: Vec<Environment>,
        deleted: Vec<Environment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.environments = envs;
        self.environments.sort_by_key(|e| e.name.to_lowercase());
        self.refresh_env_select(window, cx);
        cx.notify();
        let Some(files) = self.files.clone() else {
            return;
        };
        let envs = self.environments.clone();
        let task = cx.background_spawn(async move {
            let mut lines = Vec::new();
            for e in &deleted {
                if let Err(err) = files.delete_environment(e) {
                    lines.push(format!("{}: {err}", e.name));
                }
            }
            for e in &envs {
                match files.save_environment(e) {
                    Ok(notes) => lines.extend(
                        notes
                            .into_iter()
                            .map(|n| format!("{}: {}", n.location, n.message)),
                    ),
                    Err(err) => lines.push(format!("{}: {err}", e.name)),
                }
            }
            lines
        });
        cx.spawn_in(window, async move |this, cx| {
            let lines = task.await;
            if !lines.is_empty() {
                this.update_in(cx, |this, window, cx| {
                    this.notify_lines("Environments saved with problems", &lines, window, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// Makes an environment active (`None`: no environment) and remembers it.
    pub(crate) fn set_active_env(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_env = id;
        self.refresh_env_select(window, cx);
        self.save_settings(cx);
        cx.notify();
    }

    // ---- commands ----

    /// Runs what the user picked in the command palette.
    pub(crate) fn run_palette_target(
        &mut self,
        target: PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::sidebar::{MenuAction, RowKind, Target};
        match target {
            PaletteTarget::Tab(ix) => self.activate(ix, window, cx),
            PaletteTarget::Request(o) => {
                let path = self
                    .collections
                    .iter()
                    .find(|c| c.id == o.collection_id)
                    .and_then(|c| c.find_request(&o.request_id));
                if let Some(path) = path {
                    let kind = RowKind::Tree(Target::Request {
                        cid: o.collection_id,
                        path,
                    });
                    self.menu_action(&kind, MenuAction::Open, window, cx);
                }
            }
            PaletteTarget::History(id) => {
                self.menu_action(&RowKind::History(id), MenuAction::Open, window, cx)
            }
            PaletteTarget::Environment(id) => self.set_active_env(id, window, cx),
            PaletteTarget::Command(make) => {
                // Workspace actions are handled on the workspace element, so
                // dispatch from inside it.
                if !self.focus.contains_focused(window, cx) {
                    window.focus(&self.focus, cx);
                }
                window.dispatch_action(make(), cx);
            }
        }
    }

    fn save_active_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().cloned() else {
            return;
        };
        match tab.read(cx).spec(cx) {
            Ok(spec) => crate::dialogs::save_request(self, tab, spec, window, cx),
            Err(e) => tab.update(cx, |t, cx| t.show_validation(Some(e), cx)),
        }
    }

    pub(crate) fn prompt_new_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = cx.entity().downgrade();
        crate::dialogs::prompt_name(
            window,
            cx,
            "New collection",
            "My Collection",
            "Create",
            move |name, window, cx| {
                ws.update(cx, |this, cx| {
                    this.add_collection(Collection::new(name), window, cx)
                })
                .ok();
            },
        );
    }

    pub(crate) fn confirm_clear_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history_items.is_empty() {
            self.toast("History is already empty.", window, cx);
            return;
        }
        let ws = cx.entity().downgrade();
        crate::dialogs::confirm(
            window,
            cx,
            "Clear history?".into(),
            "All history entries are deleted from this computer.".into(),
            "Clear history",
            move |_, cx| {
                ws.update(cx, |this, cx| this.delete_history(None, cx)).ok();
            },
        );
    }

    // ---- rendering ----

    fn set_vertical(&mut self, vertical: bool, cx: &mut Context<Self>) {
        self.vertical = vertical;
        for t in &self.tabs {
            t.update(cx, |t, cx| t.set_vertical(vertical, cx));
        }
        cx.notify();
    }

    fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        let v = !self.vertical;
        self.set_vertical(v, cx);
        self.save_settings(cx);
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = !cx.theme().is_dark();
        style::set_theme(dark, window, cx);
        self.theme = Some(if dark {
            oxide_storage::ThemeChoice::Dark
        } else {
            oxide_storage::ThemeChoice::Light
        });
        self.save_settings(cx);
    }

    fn save_settings(&self, cx: &mut Context<Self>) {
        if self.loading {
            return; // do not overwrite settings that have not been read yet
        }
        let Some(dir) = self.services.data_dir.clone() else {
            return;
        };
        let settings = oxide_storage::Settings {
            active_environment: self.active_env.clone(),
            stacked_layout: self.vertical,
            theme: self.theme,
        };
        cx.background_spawn(async move {
            if let Err(e) = settings.save(&dir) {
                tracing::warn!(error = %e, "settings not saved");
            }
        })
        .detach();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let env_vars = self.active_environment().map(|e| e.vars.len());
        let search = self.render_search_trigger(cx);
        let theme = cx.theme();
        h_flex()
            .h(px(36.))
            .px_3()
            .gap_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("Oxide API"),
            )
            .child(div().flex_1())
            .child(search)
            .child(div().flex_1())
            .child(
                div()
                    .w(px(180.))
                    .child(Select::new(&self.env_select).xsmall().menu_width(px(220.))),
            )
            .child(
                Button::new("edit-envs")
                    .ghost()
                    .xsmall()
                    .label("Environments…")
                    .tooltip(match env_vars {
                        Some(n) => format!("Edit environments ({n} variables active)"),
                        None => "Edit environments".to_string(),
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        crate::dialogs::environments(this, window, cx)
                    })),
            )
            .child(
                Button::new("export-all")
                    .ghost()
                    .xsmall()
                    .label("Export all…")
                    .tooltip(
                        "Export every collection and environment to a folder, in Postman format",
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        crate::dialogs::export_all(this, window, cx)
                    })),
            )
            .child(
                Button::new("layout")
                    .ghost()
                    .xsmall()
                    .label(if self.vertical {
                        "Side by side"
                    } else {
                        "Stacked"
                    })
                    .tooltip(if cfg!(target_os = "macos") {
                        "Toggle request/response layout (⌘\\)"
                    } else {
                        "Toggle request/response layout (Ctrl+\\)"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_layout(cx))),
            )
            .child(
                Button::new("theme")
                    .ghost()
                    .xsmall()
                    .label(if theme.is_dark() { "Light" } else { "Dark" })
                    .tooltip("Toggle light/dark theme")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_theme(window, cx))),
            )
            .child(
                Button::new("shortcuts")
                    .ghost()
                    .xsmall()
                    .label("?")
                    .tooltip(if cfg!(target_os = "macos") {
                        "Keyboard shortcuts (⌘/)"
                    } else {
                        "Keyboard shortcuts (Ctrl+/)"
                    })
                    .on_click(|_, window, cx| crate::dialogs::shortcuts(window, cx)),
            )
    }

    /// A quiet search field look-alike that opens the command palette, so the
    /// palette can be found without knowing its shortcut.
    fn render_search_trigger(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .id("palette-trigger")
            .w(px(280.))
            .h(px(24.))
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .text_color(theme.muted_foreground)
            .cursor_pointer()
            .hover(|s| s.border_color(theme.muted_foreground))
            .on_click(cx.listener(|this, _, window, cx| {
                command_palette::open(this, PaletteMode::All, window, cx)
            }))
            .child(div().flex_1().child("Search requests and commands…"))
            .child(if cfg!(target_os = "macos") {
                "⌘K"
            } else {
                "Ctrl+K"
            })
            .into_any_element()
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let hovered = self.hovered_tab;
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let t = tab.read(cx);
            let method = t.method_label(cx);
            let active = ix == self.active;
            let color = style::method_color(&method, cx);
            let label = tab_label(&t.name, &method, t.origin.is_some(), &t.url_text(cx));
            // The close button shows on the active or hovered tab; otherwise an
            // unsaved tab shows its dot in the same place, so nothing shifts.
            let show_close = active || hovered == Some(ix);
            let dirty = t.dirty;
            h_flex()
                .id(("tab", ix))
                .h_full()
                .pl_3()
                .pr_1()
                .gap_1p5()
                .max_w(px(220.))
                .flex_none()
                .border_r_1()
                .border_color(theme.border)
                .text_xs()
                .cursor_pointer()
                .relative()
                .when(active, |el| {
                    el.bg(theme.background)
                        .text_color(theme.foreground)
                        // Accent line on top marks the active tab.
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .h(px(2.))
                                .bg(theme.primary),
                        )
                })
                .when(!active, |el| {
                    el.text_color(theme.muted_foreground)
                        .hover(|s| s.bg(theme.secondary_hover))
                })
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    let next = if *over {
                        Some(ix)
                    } else if this.hovered_tab == Some(ix) {
                        None
                    } else {
                        this.hovered_tab
                    };
                    if next != this.hovered_tab {
                        this.hovered_tab = next;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(ix, window, cx);
                    }),
                )
                .child(
                    div()
                        .text_color(color)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(method),
                )
                .child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(label),
                )
                .child(
                    div()
                        .w(px(20.))
                        .flex_none()
                        .flex()
                        .justify_center()
                        .map(|el| {
                            if show_close {
                                el.child(
                                    Button::new(("close-tab", ix))
                                        .ghost()
                                        .xsmall()
                                        .label(if dirty && hovered != Some(ix) {
                                            "●"
                                        } else {
                                            "×"
                                        })
                                        .when(dirty && hovered != Some(ix), |b| {
                                            b.text_color(theme.warning)
                                        })
                                        .tooltip(if cfg!(target_os = "macos") {
                                            "Close tab (⌘W, middle-click)"
                                        } else {
                                            "Close tab (Ctrl+W, middle-click)"
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(ix, window, cx);
                                        })),
                                )
                            } else if dirty {
                                el.text_color(theme.warning).child("●")
                            } else {
                                el
                            }
                        }),
                )
        });
        h_flex()
            .h(px(32.))
            .flex_none()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id("tab-strip")
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                Button::new("new-tab")
                    .ghost()
                    .xsmall()
                    .label("+")
                    .tooltip(if cfg!(target_os = "macos") {
                        "New request (⌘T)"
                    } else {
                        "New request (Ctrl+T)"
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_tab(window, cx);
                        this.activate(this.tabs.len() - 1, window, cx);
                    })),
            )
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.loading
    }
}

/// What a tab shows next to its method: the request's name, or for an
/// unsaved request its URL path. A leading method in the name ("GET ping")
/// is dropped because the method is shown already.
pub(crate) fn tab_label(name: &str, method: &str, saved: bool, url: &str) -> String {
    let name = name.trim();
    let from_url = !saved && (name == "Untitled" || name == url.trim());
    let label = if from_url {
        let short = url_label(url);
        if short.is_empty() {
            "Untitled".to_string()
        } else {
            short
        }
    } else {
        name.to_string()
    };
    match label.split_once(' ') {
        Some((first, rest)) if first == method && !rest.trim().is_empty() => {
            rest.trim().to_string()
        }
        _ => label,
    }
}

/// `https://api.example.com/v1/orders?x=1` → `/v1/orders`; `{{base}}/json` → `/json`.
fn url_label(url: &str) -> String {
    let url = url.trim();
    let no_query = url.split(['?', '#']).next().unwrap_or("");
    let rest = match no_query.split_once("://") {
        Some((_, r)) => r,
        None => no_query,
    };
    let rest = match rest.strip_prefix("{{") {
        Some(r) => r.split_once("}}").map(|(_, p)| p).unwrap_or(""),
        None => rest,
    };
    match rest.find('/') {
        Some(i) if rest[i..].len() > 1 => rest[i..].to_string(),
        // No path: the host (or variable) is the most telling part.
        _ => {
            let host = rest.trim_end_matches('/');
            if host.is_empty() { no_query } else { host }.to_string()
        }
    }
}

/// Shown while files are dragged over the window.
fn drop_overlay(cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div().absolute().inset_0().p_4().child(
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .rounded_lg()
            .border_2()
            .border_dashed()
            .border_color(theme.primary)
            .bg(theme.background.opacity(0.92))
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Drop to import"),
            )
            .child(
                div().text_sm().text_color(theme.muted_foreground).child(
                    "Postman collections (v2.0/v2.1) and environments, several files at once",
                ),
            ),
    )
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // After a dialog closes nothing has focus, and keyboard shortcuts would
        // stop working until the user clicks somewhere. Take the focus back.
        if window.focused(cx).is_none() {
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| {
                if window.focused(cx).is_none() {
                    window.focus(&focus, cx);
                }
            });
        }
        if self.file_drag && !cx.has_active_drag() {
            // The drag left the window without a drop.
            self.file_drag = false;
        }
        let sidebar = self
            .sidebar_visible
            .then(|| crate::sidebar::render(self, window, cx));
        let main = v_flex()
            .size_full()
            .child(self.render_tab_strip(cx))
            .when_some(self.active_tab().cloned(), |el, tab| {
                el.child(div().flex_1().min_h_0().child(tab))
            });
        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| {
                let ix = this.active;
                this.send_tab(ix, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelRequest, _, cx| {
                if let Some(t) = this.active_tab().cloned() {
                    t.update(cx, |t, cx| t.cancel(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FocusUrl, window, cx| {
                if let Some(t) = this.active_tab() {
                    RequestTab::focus_url(t, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &SaveRequest, window, cx| this.save_active(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.new_tab(window, cx);
                this.activate(this.tabs.len() - 1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                if !this.confirm_quit(window, cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let ix = this.active;
                this.close_tab(ix, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &ToggleTheme, window, cx| this.toggle_theme(window, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| {
                command_palette::open(this, PaletteMode::All, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenCommands, window, cx| {
                command_palette::open(this, PaletteMode::Commands, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchEnvironment, window, cx| {
                command_palette::open(this, PaletteMode::Environments, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SaveRequestAs, window, cx| this.save_active_as(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Import, window, cx| {
                    crate::dialogs::import(this, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &CopyAsCurl, window, cx| {
                if let Some(t) = this.active_tab().cloned() {
                    t.update(cx, |t, cx| t.copy_curl(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &EditEnvironments, window, cx| {
                crate::dialogs::environments(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ExportAll, window, cx| {
                crate::dialogs::export_all(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewCollection, window, cx| {
                this.prompt_new_collection(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ClearHistory, window, cx| {
                this.confirm_clear_history(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PrevTab, window, cx| this.cycle_tab(false, window, cx)),
            )
            .on_action(cx.listener(|this, a: &ActivateTab, window, cx| {
                // Like browsers: 9 is always the last tab.
                let ix = if a.0 >= 8 {
                    this.tabs.len().saturating_sub(1)
                } else {
                    a.0
                };
                this.activate(ix, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &ReopenClosedTab, window, cx| this.reopen_closed(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &DuplicateTab, window, cx| this.duplicate_active(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FocusFilter, window, cx| this.focus_filter(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.sidebar_visible = !this.sidebar_visible;
                if !this.sidebar_visible
                    && let Some(t) = this.active_tab()
                {
                    RequestTab::focus_url(t, window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleLayout, _, cx| this.toggle_layout(cx)))
            .on_action(cx.listener(|this, a: &ShowRequestSection, window, cx| {
                if let Some(t) = this.active_tab().cloned() {
                    t.update(cx, |t, cx| t.show_request_section(a.0, window, cx));
                }
            }))
            .on_action(cx.listener(|this, a: &ShowResponseTab, _, cx| {
                if let Some(t) = this.active_tab().cloned() {
                    t.update(cx, |t, cx| t.show_response_tab(a.0, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CopyResponseBody, _, cx| {
                if let Some(t) = this.active_tab().cloned() {
                    t.update(cx, |t, cx| t.copy_response_body(cx));
                }
            }))
            .on_action(
                cx.listener(|_, _: &ShowShortcuts, window, cx| {
                    crate::dialogs::shortcuts(window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FilterUp, _, cx| this.move_sidebar_cursor(false, cx)))
            .on_action(
                cx.listener(|this, _: &FilterDown, _, cx| this.move_sidebar_cursor(true, cx)),
            )
            .on_drag_move::<ExternalPaths>(cx.listener(|this, _, _, cx| {
                if !this.file_drag {
                    this.file_drag = true;
                    cx.notify();
                }
            }))
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.file_drag = false;
                crate::dialogs::import_paths(paths.paths().to_vec(), window, cx);
                cx.notify();
            }))
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(match sidebar {
                    Some(sidebar) => h_resizable("sidebar-split")
                        .child(
                            resizable_panel()
                                .size(px(260.))
                                .size_range(px(180.)..px(480.))
                                .child(sidebar),
                        )
                        .child(resizable_panel().child(main))
                        .into_any_element(),
                    None => main.into_any_element(),
                }),
            )
            // Last, so it is painted above everything else.
            .when(self.file_drag, |el| el.child(drop_overlay(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_labels() {
        assert_eq!(tab_label("Untitled", "GET", false, ""), "Untitled");
        assert_eq!(
            tab_label(
                "Untitled",
                "GET",
                false,
                "https://api.example.com/v1/orders?x=1"
            ),
            "/v1/orders"
        );
        assert_eq!(
            tab_label("Untitled", "GET", false, "https://api.example.com"),
            "api.example.com"
        );
        assert_eq!(
            tab_label("Untitled", "GET", false, "{{base_url}}/json?limit=2"),
            "/json"
        );
        assert_eq!(
            tab_label("Untitled", "GET", false, "{{base_url}}"),
            "{{base_url}}"
        );
        let url = "https://x.dev/a/b";
        assert_eq!(tab_label(url, "GET", false, url), "/a/b");
        assert_eq!(tab_label("GET ping", "GET", true, "https://x.dev"), "ping");
        assert_eq!(tab_label("Get order", "GET", true, ""), "Get order");
        assert_eq!(tab_label("GET", "GET", true, ""), "GET");
        assert_eq!(tab_label("List orders", "GET", true, ""), "List orders");
    }
}
