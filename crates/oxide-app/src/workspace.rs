//! The main window: toolbar, sidebar, request tabs.
//!
//! The workspace owns the user's library (collections, environments,
//! history). Disk and credential-store work runs on the background executor;
//! the UI thread only applies results.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableElement as _,
    select::{Select, SelectEvent, SelectState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::{Collection, Environment, Example, Item, SavedRequest};
use oxide_core::{Auth, RequestSpec, Variables};
use oxide_storage::{FileStore, History, HistoryEntry, HistoryLimits, KeyringStore, SecretStore};

use crate::request_tab::{Origin, RequestTab, TabEvent};
use crate::{
    CancelRequest, CloseTab, FocusUrl, NewTab, NextTab, PreviousTab, Quit, SaveRequest,
    SearchRequests, SendRequest, Services, SwitchTab, ToggleTheme, style,
};

pub const NO_ENVIRONMENT: &str = "No environment";

/// Where "Save" puts a new request.
pub enum Destination {
    Existing(String),
    /// A new collection with this name.
    New(String),
}
const HISTORY_SHOWN: u32 = 300;
const MAX_COMPARED_REQUESTS: usize = 4;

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
    comparison_tabs: Vec<Entity<RequestTab>>,
    show_comparison: bool,
    vertical: bool,
    compact: bool,
    show_sidebar: bool,
    show_inspector: bool,
    tab_scroll: ScrollHandle,
    pinned_scroll: ScrollHandle,
    comparison_scroll: ScrollHandle,
    theme: Option<oxide_storage::ThemeChoice>,
    pub(crate) collections: Vec<Collection>,
    pub(crate) environments: Vec<Environment>,
    pub(crate) active_env: Option<String>,
    env_select: Entity<SelectState<Vec<SharedString>>>,
    pub(crate) files: Option<Arc<FileStore>>,
    pub(crate) history: Option<Arc<History>>,
    pub(crate) history_items: Vec<HistoryEntry>,
    snapshots: VecDeque<(i64, crate::response_compare::Snapshot)>,
    reference: Option<i64>,
    pub(crate) sidebar_mode: SidebarMode,
    /// Files from outside are being dragged over the window.
    file_drag: bool,
    pub(crate) filter: Entity<InputState>,
    pub(crate) collapsed: HashSet<String>,
    pub(crate) sidebar_rows: Vec<crate::sidebar::Row>,
    pub(crate) sidebar_scroll: UniformListScrollHandle,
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
                    this.refresh_variable_previews(cx);
                    this.save_settings(cx);
                    cx.notify();
                },
            ),
            cx.observe(&filter, |_, _, cx| cx.notify()),
            cx.observe_window_bounds(window, |this, window, cx| {
                let compact = window.viewport_size().width < style::STACKED_BREAKPOINT;
                if this.compact != compact {
                    this.compact = compact;
                    this.set_vertical(this.vertical, cx);
                }
            }),
        ];

        let mut this = Self {
            services,
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            comparison_tabs: Vec::new(),
            show_comparison: false,
            vertical: false,
            compact: window.viewport_size().width < style::STACKED_BREAKPOINT,
            show_sidebar: true,
            show_inspector: false,
            tab_scroll: ScrollHandle::new(),
            pinned_scroll: ScrollHandle::new(),
            comparison_scroll: ScrollHandle::new(),
            theme: None,
            collections: Vec::new(),
            environments: Vec::new(),
            active_env: None,
            env_select,
            files: None,
            history: None,
            history_items: Vec::new(),
            snapshots: VecDeque::new(),
            reference: None,
            sidebar_mode: SidebarMode::Collections,
            file_drag: false,
            filter,
            collapsed: HashSet::new(),
            sidebar_rows: Vec::new(),
            sidebar_scroll: UniformListScrollHandle::new(),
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
        self.show_sidebar = !loaded.settings.sidebar_hidden;
        self.show_inspector = loaded.settings.inspector_open;
        if self.tabs.len() == 1
            && self.tabs[0].read(cx).origin.is_none()
            && !self.tabs[0].read(cx).dirty
        {
            let mut active = None;
            let mut comparison = Vec::new();
            for (index, saved) in loaded.settings.open_tabs.into_iter().enumerate() {
                let origin = Origin {
                    collection_id: saved.collection_id,
                    request_id: saved.request_id,
                };
                if !self.open_origin(&origin, window, cx) {
                    continue;
                }
                if let Some(tab) = self.active_tab() {
                    tab.update(cx, |tab, cx| {
                        tab.pinned = saved.pinned;
                        cx.notify();
                    });
                }
                if Some(index) == loaded.settings.active_tab {
                    active = Some(self.active);
                }
                if let Some(position) = loaded
                    .settings
                    .comparison_tabs
                    .iter()
                    .position(|saved| *saved == index)
                    && let Some(tab) = self.active_tab().cloned()
                {
                    comparison.push((position, tab));
                }
            }
            self.tab_scroll.scroll_to_item(0);
            self.pinned_scroll.scroll_to_item(0);
            if let Some(index) = active {
                self.activate(index, window, cx);
            }
            comparison.sort_by_key(|(position, _)| *position);
            self.comparison_tabs = comparison
                .into_iter()
                .map(|(_, tab)| tab)
                .take(MAX_COMPARED_REQUESTS)
                .collect();
            self.show_comparison = loaded
                .settings
                .comparison_open
                .unwrap_or(!self.comparison_tabs.is_empty());
            self.set_vertical(self.vertical, cx);
        }
        self.loading = false;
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
        let vertical = self.vertical || self.compact;
        let tab = cx.new(|cx| {
            let mut t = RequestTab::new(services, window, cx);
            t.set_layout(vertical, false, cx);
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
                    environment,
                    snapshot,
                } => this.record_history(
                    (**spec).clone(),
                    outcome.clone(),
                    origin.clone(),
                    environment.clone(),
                    snapshot.clone(),
                    cx,
                ),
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
        let Some(tab) = self.tabs.get(ix).cloned() else {
            return;
        };
        self.active = ix;
        self.reveal_active_tab(cx);
        if self.show_comparison {
            self.show_comparison = false;
            self.set_vertical(self.vertical, cx);
        }
        RequestTab::focus_url(&tab, window, cx);
        self.save_settings(cx);
        cx.notify();
    }

    fn reveal_active_tab(&self, cx: &App) {
        let pinned = self
            .tabs
            .iter()
            .take_while(|tab| tab.read(cx).pinned)
            .count();
        if self.active < pinned {
            self.pinned_scroll.scroll_to_item(self.active);
        } else {
            self.tab_scroll.scroll_to_item(self.active - pinned);
        }
    }

    fn command_tab_index(&self, window: &Window, cx: &App) -> Option<usize> {
        if !self.show_comparison {
            return self.active_tab().map(|_| self.active);
        }
        let tab = self
            .comparison_tabs
            .iter()
            .find(|tab| tab.read(cx).contains_focus(window, cx))
            .or_else(|| {
                self.active_tab()
                    .filter(|tab| self.comparison_tabs.contains(tab))
            })
            .or_else(|| self.comparison_tabs.first())?;
        self.tabs.iter().position(|candidate| candidate == tab)
    }

    fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tabs.len();
        if count > 1 {
            let step = if forward { 1 } else { count - 1 };
            self.activate((self.active + step) % count, window, cx);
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
        self.comparison_tabs.retain(|candidate| *candidate != tab);
        tab.update(cx, |t, cx| t.cancel(cx));
        if self.tabs.is_empty() {
            self.new_tab(window, cx);
        }
        if self.active >= self.tabs.len() || self.active > ix {
            self.active = self.active.saturating_sub(1).min(self.tabs.len() - 1);
        }
        if self.show_comparison {
            self.reveal_active_tab(cx);
            self.set_vertical(self.vertical, cx);
            self.save_settings(cx);
        } else {
            self.activate(self.active, window, cx);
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
        if let Some(ix) = self.tabs.iter().position(|t| *t == tab) {
            self.activate(ix, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn open_origin(
        &mut self,
        origin: &Origin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let request = self
            .collections
            .iter()
            .find(|collection| collection.id == origin.collection_id)
            .and_then(|collection| {
                collection
                    .find_request(&origin.request_id)
                    .and_then(|path| collection.item(&path))
            });
        let Some(Item::Request(request)) = request else {
            return false;
        };
        let request = request.clone();
        self.open_request(
            &request.name,
            &request.spec,
            Some(origin.clone()),
            window,
            cx,
        );
        true
    }

    fn toggle_pin(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_tab().cloned();
        let tab = self.tabs.remove(ix);
        tab.update(cx, |tab, cx| {
            tab.pinned = !tab.pinned;
            cx.notify();
        });
        let boundary = self
            .tabs
            .iter()
            .take_while(|tab| tab.read(cx).pinned)
            .count();
        self.tabs.insert(boundary, tab);
        if let Some(active) = active {
            self.active = self.tabs.iter().position(|tab| *tab == active).unwrap_or(0);
        }
        self.reveal_active_tab(cx);
        self.save_settings(cx);
        window.refresh();
        cx.notify();
    }

    pub(crate) fn comparison_contains(&self, tab: &Entity<RequestTab>) -> bool {
        self.comparison_tabs.contains(tab)
    }

    pub(crate) fn compare_tab(
        &mut self,
        previous: Option<Entity<RequestTab>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.comparison_tabs.is_empty() {
            self.comparison_tabs.extend(previous);
        }
        if let Some(active) = self.active_tab().cloned() {
            self.add_to_comparison(active, window, cx);
        }
    }

    pub(crate) fn add_to_comparison(
        &mut self,
        tab: Entity<RequestTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tabs.contains(&tab) {
            return;
        }
        if !self.comparison_contains(&tab) {
            if self.comparison_tabs.len() == MAX_COMPARED_REQUESTS {
                self.toast(
                    "Remove a request before adding another to the comparison.",
                    window,
                    cx,
                );
            } else {
                self.comparison_tabs.push(tab);
            }
        }
        self.set_comparison_view(true, cx);
    }

    fn set_comparison_view(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_comparison = show;
        self.set_vertical(self.vertical, cx);
        self.save_settings(cx);
    }

    fn render_view_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        TabBar::new("workspace-view")
            .small()
            .segmented()
            .selected_index(usize::from(self.show_comparison))
            .child(Tab::new().label("Request"))
            .child(Tab::new().label(if self.comparison_tabs.is_empty() {
                "Compare".into()
            } else {
                format!("Compare ({})", self.comparison_tabs.len())
            }))
            .on_click(cx.listener(|this, index: &usize, window, cx| {
                let show = *index == 1;
                if show && this.comparison_tabs.is_empty() {
                    this.comparison_tabs.extend(this.active_tab().cloned());
                }
                this.set_comparison_view(show, cx);
                if !show && let Some(tab) = this.active_tab() {
                    RequestTab::focus_url(tab, window, cx);
                }
            }))
    }

    fn render_comparison(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let len = self.comparison_tabs.len();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .flex_wrap()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_sm().child("Compare requests"))
                    .child(div().flex_1())
                    .child(
                        Button::new("add-comparison")
                            .small()
                            .icon(IconName::Plus)
                            .label("Add request")
                            .disabled(
                                len >= MAX_COMPARED_REQUESTS
                                    || self.tabs.iter().all(|tab| self.comparison_contains(tab)),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::search::open_comparison_picker(this, window, cx)
                            })),
                    )
                    .child(
                        Button::new("run-comparison")
                            .small()
                            .primary()
                            .label(format!("Send all ({len})"))
                            .disabled(len == 0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let indices: Vec<_> = this
                                    .comparison_tabs
                                    .iter()
                                    .filter_map(|tab| {
                                        this.tabs.iter().position(|candidate| candidate == tab)
                                    })
                                    .collect();
                                for index in indices {
                                    this.send_tab(index, window, cx);
                                }
                            })),
                    ),
            )
            .when(len == 0, |view| {
                view.child(
                    div()
                        .p_3()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Add requests from your open tabs to compare them side by side."),
                )
            })
            .child(
                h_flex()
                    .id("comparison-panes")
                    .overflow_x_scroll()
                    .track_scroll(&self.comparison_scroll)
                    .min_h_0()
                    .flex_1()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .children(self.comparison_tabs.iter().map(|tab| {
                        let name = tab.read(cx).name.clone();
                        let open_tab = tab.clone();
                        let remove_tab = tab.clone();
                        v_flex()
                            .h_full()
                            .flex_1()
                            .min_w(px(280.))
                            .border_1()
                            .border_color(theme.border)
                            .rounded(style::CONTROL_RADIUS)
                            .child(
                                h_flex()
                                    .px_2()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name),
                                    )
                                    .child(
                                        Button::new(("open-comparison-request", tab.entity_id()))
                                            .ghost()
                                            .small()
                                            .label("Open request")
                                            .tooltip("Open this tab in the single-request view")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if let Some(index) = this
                                                    .tabs
                                                    .iter()
                                                    .position(|tab| *tab == open_tab)
                                                {
                                                    this.activate(index, window, cx);
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new(("remove-comparison", tab.entity_id()))
                                            .ghost()
                                            .small()
                                            .icon(IconName::Close)
                                            .accessibility_label("Remove from comparison")
                                            .tooltip("Remove from comparison")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.comparison_tabs
                                                    .retain(|candidate| *candidate != remove_tab);
                                                this.set_vertical(this.vertical, cx);
                                                this.save_settings(cx);
                                            })),
                                    ),
                            )
                            .child(div().flex_1().min_h_0().child(tab.clone()))
                    }))
                    .horizontal_scrollbar(&self.comparison_scroll),
            )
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
        let source_settings: Option<crate::auth_editor::SourceSettings> = origin.map(|origin| {
            let workspace = cx.weak_entity();
            std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                workspace
                    .update(cx, |this, cx| {
                        let Some(collection) = this
                            .collections
                            .iter()
                            .find(|c| c.id == origin.collection_id)
                        else {
                            return;
                        };
                        let Some(request_path) = collection.find_request(&origin.request_id) else {
                            return;
                        };
                        let Some((_, parent)) = request_path.split_last() else {
                            return;
                        };
                        let path = collection.inherited_auth_source_path(parent);
                        let cid = collection.id.clone();
                        let target = if path.is_empty() {
                            crate::sidebar::Target::Collection { cid }
                        } else {
                            crate::sidebar::Target::Folder {
                                cid,
                                path: path.to_vec(),
                            }
                        };
                        crate::dialogs::item_settings(this, target, window, cx);
                    })
                    .ok();
            }) as crate::auth_editor::SourceSettings
        });
        tab.update(cx, |t, cx| match found {
            Some((examples, auth, source)) => {
                t.set_context(examples, auth, Some(source), source_settings, cx)
            }
            None => t.set_context(Vec::new(), Auth::None, None, None, cx),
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
        let environment = self.active_environment().map(|env| env.name.clone());
        tab.update(cx, |t, cx| t.send(vars, environment, window, cx));
    }

    pub(crate) fn refresh_variable_previews(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| tab.refresh_variables(cx));
        }
    }

    fn record_history(
        &mut self,
        spec: RequestSpec,
        outcome: oxide_storage::Outcome,
        origin: Option<Origin>,
        environment: Option<String>,
        snapshot: Option<crate::response_compare::Snapshot>,
        cx: &mut Context<Self>,
    ) {
        let Some(history) = self.history.clone() else {
            return;
        };
        let task = cx.background_spawn(async move {
            let request_id = origin.map(|origin| origin.request_id);
            let id = match history.record(
                &spec,
                environment.as_deref(),
                request_id.as_deref(),
                outcome,
            ) {
                Ok(entry) => Some(entry.id),
                Err(error) => {
                    tracing::warn!(%error, "history entry not recorded");
                    None
                }
            };
            (id, history.list(HISTORY_SHOWN, None).unwrap_or_default())
        });
        cx.spawn(async move |this, cx| {
            let (id, items) = task.await;
            this.update(cx, |this, cx| {
                this.history_items = items;
                if let Some((id, snapshot)) = id.zip(snapshot)
                    && this.history_items.iter().any(|entry| entry.id == id)
                {
                    this.snapshots.push_back((id, snapshot));
                    if this.snapshots.len() > 60 {
                        let drop_index = this
                            .snapshots
                            .iter()
                            .position(|(id, _)| Some(*id) != this.reference)
                            .unwrap_or(0);
                        this.snapshots.remove(drop_index);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn set_reference(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.snapshots.iter().any(|(stored, _)| *stored == id) {
            self.reference = Some(id);
            self.toast(
                "Response reference set. Use Compare in the toolbar.",
                window,
                cx,
            );
        } else {
            self.toast(
                "Text responses from the current session can be used as references.",
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn compare_response(&self, window: &mut Window, cx: &mut Context<Self>) {
        let reference = self
            .snapshots
            .iter()
            .find(|(id, _)| Some(*id) == self.reference)
            .map(|(_, snapshot)| snapshot.clone());
        let current = self.active_tab().and_then(|tab| tab.read(cx).snapshot(cx));
        match (reference, current) {
            (Some(reference), Some(current)) => {
                crate::response_compare::open(reference, current, window, cx)
            }
            (None, _) => self.toast("In History, choose Use response as reference.", window, cx),
            (_, None) => self.toast(
                "Send a request with a text response up to 256 KiB.",
                window,
                cx,
            ),
        }
    }

    pub(crate) fn delete_history(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        self.snapshots
            .retain(|(entry, _)| id.is_some_and(|id| *entry != id));
        if id.is_none() || self.reference == id {
            self.reference = None;
        }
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
            self.save_settings(cx);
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
        self.save_settings(cx);
        cx.notify();
    }

    fn save_example(
        &mut self,
        tab: &Entity<RequestTab>,
        mut example: Example,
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
        let redacted = example.redact_secrets();
        r.examples.push(example);
        let n = r.examples.len();
        self.persist_collection(&o.collection_id, window, cx);
        self.refresh_tab_context(tab, cx);
        let message = if redacted == 0 {
            format!("Saved as example {n}")
        } else {
            format!("Saved as example {n} · {redacted} credential value(s) redacted")
        };
        window.push_notification(Notification::info(message), cx);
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
        self.refresh_variable_previews(cx);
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

    // ---- rendering ----

    fn set_vertical(&mut self, vertical: bool, cx: &mut Context<Self>) {
        self.vertical = vertical;
        for t in &self.tabs {
            let comparing = self.show_comparison && self.comparison_contains(t);
            t.update(cx, |t, cx| {
                t.set_layout(vertical || self.compact || comparing, comparing, cx)
            });
        }
        cx.notify();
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
        let mut active_tab = None;
        let mut open_tabs = Vec::new();
        let mut comparison_tabs = Vec::new();
        for (index, entity) in self.tabs.iter().enumerate() {
            let tab = entity.read(cx);
            let Some(origin) = tab.origin.as_ref() else {
                continue;
            };
            if index == self.active {
                active_tab = Some(open_tabs.len());
            }
            if let Some(position) = self.comparison_tabs.iter().position(|pane| pane == entity) {
                comparison_tabs.push((position, open_tabs.len()));
            }
            open_tabs.push(oxide_storage::settings::SessionTab {
                collection_id: origin.collection_id.clone(),
                request_id: origin.request_id.clone(),
                pinned: tab.pinned,
            });
        }
        comparison_tabs.sort_by_key(|(position, _)| *position);
        let settings = oxide_storage::Settings {
            comparison_open: Some(self.show_comparison),
            comparison_tabs: comparison_tabs
                .into_iter()
                .map(|(_, index)| index)
                .collect(),
            active_environment: self.active_env.clone(),
            stacked_layout: self.vertical,
            theme: self.theme,
            sidebar_hidden: !self.show_sidebar,
            inspector_open: self.show_inspector,
            open_tabs,
            active_tab,
        };
        // One small metadata file per workspace. Writes occur in UI order so
        // a quick tab switch followed by quitting cannot restore stale tabs.
        if let Err(e) = settings.save(&dir) {
            tracing::warn!(error = %e, "settings not saved");
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let workspace = cx.weak_entity();
        let sidebar_label = if self.show_sidebar {
            "Hide sidebar"
        } else {
            "Show sidebar"
        };
        let theme_label = if theme.is_dark() {
            "Use light theme"
        } else {
            "Use dark theme"
        };
        let stacked_label = if self.vertical {
            "Prefer side by side"
        } else {
            "Prefer stacked"
        };

        h_flex()
            .h(style::TOOLBAR_HEIGHT)
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                Button::new("sidebar-toggle")
                    .ghost()
                    .small()
                    .icon(IconName::PanelLeft)
                    .accessibility_label(sidebar_label)
                    .tooltip(sidebar_label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_sidebar = !this.show_sidebar;
                        this.save_settings(cx);
                        cx.notify();
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(22.))
                            .rounded(style::CONTROL_RADIUS)
                            .bg(theme.primary)
                            .text_color(theme.primary_foreground)
                            .child(Icon::new(IconName::SquareTerminal).size(px(14.))),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Oxide API"),
                    ),
            )
            .child(div().flex_1())
            .child(
                Button::new("search-requests")
                    .ghost()
                    .small()
                    .icon(IconName::Search)
                    .label("Search")
                    .tooltip("Search requests (Ctrl+K)")
                    .on_click(
                        cx.listener(|this, _, window, cx| crate::search::open(this, window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .when(!self.compact, |element| element.child("Environment"))
                    .child(
                        div()
                            .w(if self.compact { px(142.) } else { px(180.) })
                            .child(Select::new(&self.env_select).small().menu_width(px(220.))),
                    ),
            )
            .child(self.render_view_selector(cx))
            .child(
                Button::new("collection-inspector-toggle")
                    .ghost()
                    .small()
                    .label("Inspector")
                    .tooltip("Show effective auth and variables")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_inspector = !this.show_inspector;
                        this.save_settings(cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mcp-integrations")
                    .ghost()
                    .small()
                    .label("MCP")
                    .tooltip("Connect an AI client")
                    .on_click(cx.listener(|this, _, window, cx| {
                        crate::mcp_panel::open(this.services.clone(), window, cx);
                    })),
            )
            .child(
                Button::new("workspace-actions")
                    .ghost()
                    .small()
                    .label("Workspace")
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let env = workspace.clone();
                        let export = workspace.clone();
                        let workflow = workspace.clone();
                        let compare = workspace.clone();
                        let layout = workspace.clone();
                        let theme = workspace.clone();
                        let cookies = workspace.clone();
                        menu.item(PopupMenuItem::new("Manage environments…").on_click(
                            move |_, window, cx| {
                                env.update(cx, |this, cx| {
                                    crate::dialogs::environments(this, window, cx)
                                })
                                .ok();
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Export all…").on_click(move |_, window, cx| {
                                export
                                    .update(cx, |this, cx| {
                                        crate::dialogs::export_all(this, window, cx)
                                    })
                                    .ok();
                            }),
                        )
                        .item(PopupMenuItem::new("Response diff…").on_click(
                            move |_, window, cx| {
                                compare
                                    .update(cx, |workspace, cx| {
                                        workspace.compare_response(window, cx)
                                    })
                                    .ok();
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Run workflow…").on_click(move |_, window, cx| {
                                workflow
                                    .update(cx, |workspace, cx| {
                                        crate::workflow_panel::open(workspace, window, cx)
                                    })
                                    .ok();
                            }),
                        )
                        .item(PopupMenuItem::new("Clear session cookies").on_click(
                            move |_, window, cx| {
                                cookies
                                    .update(cx, |this, cx| {
                                        this.services.engine.clear_session_cookies();
                                        this.toast("Session cookies cleared", window, cx);
                                    })
                                    .ok();
                            },
                        ))
                        .separator()
                        .item(PopupMenuItem::new(stacked_label).on_click(move |_, _, cx| {
                            layout
                                .update(cx, |this, cx| {
                                    this.set_vertical(!this.vertical, cx);
                                    this.save_settings(cx);
                                })
                                .ok();
                        }))
                        .item(
                            PopupMenuItem::new(theme_label).on_click(move |_, window, cx| {
                                theme
                                    .update(cx, |this, cx| this.toggle_theme(window, cx))
                                    .ok();
                            }),
                        )
                    }),
            )
    }

    fn render_tab_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let pinned = self
            .tabs
            .iter()
            .take_while(|tab| tab.read(cx).pinned)
            .count();
        let tab_element = |(ix, tab): (usize, &Entity<RequestTab>)| {
            let t = tab.read(cx);
            let method = t.method_label(cx);
            let active = ix == self.active;
            let name = t.name.clone();
            let comparing = self.comparison_contains(tab);
            let state = match (active, t.dirty) {
                (true, true) => ", active, unsaved",
                (true, false) => ", active",
                (false, true) => ", unsaved",
                (false, false) => "",
            };
            h_flex()
                .relative()
                .h_full()
                .w(if t.pinned { px(154.) } else { px(156.) })
                .overflow_hidden()
                .flex_none()
                .pr_1()
                .border_r_1()
                .border_color(theme.border)
                .text_color(if active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .when(active, |el| {
                    el.bg(theme.background).child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(theme.ring),
                    )
                })
                .when(self.show_comparison && comparing, |tab| {
                    tab.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(2.))
                            .bg(theme.ring.opacity(0.65)),
                    )
                })
                .child(
                    Button::new(("tab", ix))
                        .ghost()
                        .small()
                        .compact()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .tooltip(name.clone())
                        .accessibility_label(format!(
                            "{method} {name}{state}{}",
                            if comparing { ", in comparison" } else { "" }
                        ))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .gap_1()
                                .px_1()
                                .child(div().flex_none().child(style::method_label(&method, cx)))
                                .child(div().flex_1().min_w_0().truncate().child(name))
                                .when(t.dirty, |el| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .size(px(6.))
                                            .rounded_full()
                                            .bg(theme.warning),
                                    )
                                }),
                        ),
                )
                .when(t.origin.is_some() && (active || t.pinned), |el| {
                    let pinned = t.pinned;
                    el.child(
                        Button::new(("pin-tab", ix))
                            .ghost()
                            .xsmall()
                            .w(px(20.))
                            .flex_none()
                            .child(Icon::new(IconName::Pin).size(px(12.)))
                            .accessibility_label(if pinned { "Unpin tab" } else { "Pin tab" })
                            .tooltip(if pinned { "Unpin tab" } else { "Pin tab" })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.toggle_pin(ix, window, cx)
                            })),
                    )
                })
                .child(
                    Button::new(("close-tab", ix))
                        .ghost()
                        .xsmall()
                        .w(px(20.))
                        .flex_none()
                        .icon(IconName::Close)
                        .accessibility_label(format!("Close {}", t.name))
                        .tooltip("Close tab")
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.close_tab(ix, window, cx)),
                        ),
                )
        };
        let new_tab_label = if cfg!(target_os = "macos") {
            "New request (⌘T)"
        } else {
            "New request (Ctrl+T)"
        };
        h_flex()
            .h(style::TAB_STRIP_HEIGHT)
            .flex_none()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .when(pinned > 0, |row| {
                row.child(
                    h_flex()
                        .id("pinned-tab-strip")
                        .h_full()
                        .max_w(px(316.))
                        .min_w_0()
                        .overflow_x_scroll()
                        .track_scroll(&self.pinned_scroll)
                        .border_r_1()
                        .border_color(theme.border)
                        .children(self.tabs.iter().enumerate().take(pinned).map(tab_element)),
                )
            })
            .child(
                h_flex()
                    .id("tab-strip")
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll)
                    .children(self.tabs.iter().enumerate().skip(pinned).map(tab_element)),
            )
            .child(
                Button::new("open-tabs")
                    .ghost()
                    .small()
                    .icon(IconName::List)
                    .label(format!("Tabs ({})", self.tabs.len()))
                    .tooltip(if cfg!(target_os = "macos") {
                        "Find an open tab (⌘⇧K)"
                    } else {
                        "Find an open tab (Ctrl+Shift+K)"
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        crate::search::open_tabs(this, window, cx)
                    })),
            )
            .child(
                Button::new("new-tab")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .accessibility_label("New request")
                    .tooltip(new_tab_label)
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
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Postman exports and OpenAPI 3 specifications"),
            ),
    )
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.file_drag && !cx.has_active_drag() {
            // The drag left the window without a drop.
            self.file_drag = false;
        }
        let sidebar_visible = self.show_sidebar && !(self.compact && self.show_inspector);
        let sidebar = sidebar_visible.then(|| crate::sidebar::render(self, window, cx));
        let inspector = self
            .show_inspector
            .then(|| crate::inspector::render(self, cx).into_any_element());
        let content = if self.show_comparison {
            self.render_comparison(cx).into_any_element()
        } else {
            div()
                .size_full()
                .children(self.active_tab().cloned())
                .into_any_element()
        };
        let main = v_flex()
            .size_full()
            .child(self.render_tab_strip(cx))
            .child(div().flex_1().min_h_0().child(content));
        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| {
                if let Some(ix) = this.command_tab_index(window, cx) {
                    this.send_tab(ix, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelRequest, window, cx| {
                if let Some(ix) = this.command_tab_index(window, cx) {
                    this.tabs[ix].update(cx, |t, cx| t.cancel(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SearchRequests, window, cx| {
                crate::search::open(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchTab, window, cx| {
                crate::search::open_tabs(this, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusUrl, window, cx| {
                if let Some(ix) = this.command_tab_index(window, cx) {
                    RequestTab::focus_url(&this.tabs[ix], window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SaveRequest, window, cx| {
                if let Some(ix) = this.command_tab_index(window, cx) {
                    this.active = ix;
                    this.reveal_active_tab(cx);
                    this.save_active(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.new_tab(window, cx);
                this.activate(this.tabs.len() - 1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Quit, window, cx| {
                if !this.confirm_quit(window, cx) {
                    cx.quit();
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.cycle_tab(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.cycle_tab(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(ix) = this.command_tab_index(window, cx) {
                    this.close_tab(ix, window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &ToggleTheme, window, cx| this.toggle_theme(window, cx)),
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
                div().flex_1().min_h_0().child(
                    h_resizable("sidebar-split")
                        .child(
                            resizable_panel()
                                .visible(sidebar_visible)
                                .size(style::SIDEBAR_WIDTH)
                                .size_range(style::SIDEBAR_MIN_WIDTH..style::SIDEBAR_MAX_WIDTH)
                                .children(sidebar),
                        )
                        .child(
                            resizable_panel().child(
                                h_flex()
                                    .size_full()
                                    .child(div().min_w_0().flex_1().h_full().child(main))
                                    .children(inspector),
                            ),
                        ),
                ),
            )
            // Last, so it is painted above everything else.
            .when(self.file_drag, |el| el.child(drop_overlay(cx)))
    }
}
