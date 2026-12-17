//! Workspace search across saved requests and retained history.

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, WindowExt as _, h_flex,
    list::{List, ListDelegate, ListItem, ListState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::Item;
use oxide_storage::history::HistorySummary;

use crate::request_tab::{Origin, RequestTab};
use crate::workspace::Workspace;

#[derive(Clone)]
enum Target {
    Collection(Origin),
    History(i64),
    OpenTab(Entity<RequestTab>),
}

struct Hit {
    target: Target,
    method: SharedString,
    title: SharedString,
    detail: SharedString,
    search_text: String,
}

impl Hit {
    fn new(target: Target, method: String, title: String, detail: String) -> Self {
        Self {
            search_text: format!("{method} {title} {detail}").to_lowercase(),
            target,
            method: method.into(),
            title: title.into(),
            detail: detail.into(),
        }
    }

    fn from_history(row: HistorySummary, now: i64) -> Self {
        let status = row
            .status
            .map_or_else(|| "Failed".into(), |code| code.to_string());
        let age = crate::sidebar::ago(now.saturating_sub(row.at_ms));
        let mut detail = format!("History · {status} · {age}");
        if let Some(environment) = row.environment {
            detail.push_str(" · ");
            detail.push_str(&environment);
        }
        Self::new(Target::History(row.id), row.method, row.url, detail)
    }
}

fn collect(items: &[Item], collection: &str, breadcrumb: &str, hits: &mut Vec<Hit>) {
    for item in items {
        match item {
            Item::Folder(folder) => collect(
                &folder.items,
                collection,
                &format!("{breadcrumb} / {}", folder.name),
                hits,
            ),
            Item::Request(request) => hits.push(Hit::new(
                Target::Collection(Origin {
                    collection_id: collection.to_owned(),
                    request_id: request.id.clone(),
                }),
                request.spec.method.as_str().to_owned(),
                request.name.clone(),
                format!("{breadcrumb} · {}", request.spec.url),
            )),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Workspace,
    OpenTabs,
    Comparison,
}

struct Search {
    scope: Scope,
    workspace: WeakEntity<Workspace>,
    hits: Vec<Hit>,
    matches: Vec<usize>,
    query: String,
    selected: Option<IndexPath>,
    history_loading: bool,
    history_failed: bool,
}

impl Search {
    fn filter(&mut self) {
        let terms: Vec<_> = self.query.split_whitespace().collect();
        self.matches = self
            .hits
            .iter()
            .enumerate()
            .filter(|(_, hit)| terms.iter().all(|term| hit.search_text.contains(term)))
            .map(|(index, _)| index)
            .collect();
    }

    fn hit(&self, index: IndexPath) -> Option<&Hit> {
        self.hits.get(*self.matches.get(index.row)?)
    }
}

impl ListDelegate for Search {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        query: &str,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        self.query = query.to_lowercase();
        self.filter();
        Task::ready(())
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.matches.len()
    }

    fn render_item(
        &mut self,
        index: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let hit = self.hit(index)?;
        let muted = cx.theme().muted_foreground;
        Some(
            ListItem::new(("request-search-result", index.row)).child(
                h_flex()
                    .w_full()
                    .h(px(38.))
                    .gap_2()
                    .child(
                        div()
                            .w(px(62.))
                            .overflow_hidden()
                            .text_xs()
                            .text_color(muted)
                            .child(hit.method.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().text_sm().child(hit.title.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(hit.detail.clone()),
                            ),
                    ),
            ),
        )
    }

    fn item_accessibility_label(&self, index: IndexPath, _: &App) -> Option<SharedString> {
        let hit = self.hit(index)?;
        Some(format!("{} {} · {}", hit.method, hit.title, hit.detail).into())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let message = if self.history_loading {
            "Loading history…"
        } else if self.history_failed {
            "No matching saved requests."
        } else if self.scope != Scope::Workspace {
            "No matching open tabs."
        } else if self.query.is_empty() {
            "No saved requests or history yet."
        } else {
            "No matching requests."
        };
        div()
            .p_3()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }

    fn set_selected_index(
        &mut self,
        index: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.selected = index;
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let Some(hit) = self.selected.and_then(|index| self.hit(index)) else {
            return;
        };
        let target = hit.target.clone();
        let workspace = self.workspace.clone();
        let scope = self.scope;
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    if scope == Scope::Comparison {
                        if let Target::OpenTab(tab) = target {
                            workspace.add_to_comparison(tab, window, cx);
                        }
                    } else {
                        let previous = workspace.active_tab().cloned();
                        let compare = secondary && !matches!(target, Target::History(_));
                        open_target(workspace, target, window, cx);
                        if compare {
                            workspace.compare_tab(previous, window, cx);
                        }
                    }
                })
                .ok();
        });
    }
}

pub fn open(workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_scope(workspace, Scope::Workspace, window, cx);
}

pub fn open_tabs(workspace: &Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_scope(workspace, Scope::OpenTabs, window, cx);
}

pub fn open_comparison_picker(
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_scope(workspace, Scope::Comparison, window, cx);
}

fn open_scope(
    workspace: &Workspace,
    scope: Scope,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let mut hits = Vec::new();
    for tab in &workspace.tabs {
        let shown = tab.read(cx);
        if (scope == Scope::Workspace && shown.origin.is_none() && !shown.dirty)
            || (scope == Scope::Comparison && workspace.comparison_contains(tab))
        {
            continue;
        }
        let collection = shown.origin.as_ref().and_then(|origin| {
            workspace
                .collections
                .iter()
                .find(|c| c.id == origin.collection_id)
        });
        let mut detail = collection.map_or_else(|| "Open tab".to_string(), |c| c.name.clone());
        if shown.pinned {
            detail.push_str(" · Pinned");
        }
        if workspace.active_tab() == Some(tab) {
            detail.push_str(" · Current");
        }
        if workspace.comparison_contains(tab) {
            detail.push_str(" · In comparison");
        }
        if shown.dirty {
            detail.push_str(" · Unsaved");
        }
        hits.push(Hit::new(
            Target::OpenTab(tab.clone()),
            shown.method_label(cx).to_string(),
            shown.name.to_string(),
            detail,
        ));
    }
    if scope == Scope::Workspace {
        for collection in &workspace.collections {
            collect(
                &collection.items,
                &collection.id,
                &collection.name,
                &mut hits,
            );
        }
    }
    let title: SharedString = match scope {
        Scope::Workspace => "Search requests".into(),
        Scope::OpenTabs => format!("Open tabs ({})", hits.len()).into(),
        Scope::Comparison => "Add an open request to comparison".into(),
    };
    let history = if scope == Scope::Workspace {
        workspace.history.clone()
    } else {
        None
    };
    let mut search = Search {
        scope,
        workspace: cx.weak_entity(),
        hits,
        matches: Vec::new(),
        query: String::new(),
        selected: None,
        history_loading: history.is_some(),
        history_failed: false,
    };
    search.filter();
    let list = cx.new(|cx| {
        let mut list = ListState::new(search, window, cx).searchable(true);
        if list.delegate().items_count(0, cx) > 0 {
            list.set_selected_index(Some(IndexPath::default()), window, cx);
        }
        list
    });
    if let Some(history) = history {
        let task = cx.background_spawn(async move { history.summaries() });
        let weak = list.downgrade();
        let task = window.spawn(cx, async move |cx| {
            let history = task.await;
            weak.update_in(cx, |list, window, cx| {
                let search = list.delegate_mut();
                search.history_loading = false;
                match history {
                    Ok(rows) => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |time| time.as_millis() as i64);
                        search
                            .hits
                            .extend(rows.into_iter().map(|row| Hit::from_history(row, now)));
                    }
                    Err(_) => search.history_failed = true,
                }
                search.filter();
                if list.selected_index().is_none() && list.delegate().items_count(0, cx) > 0 {
                    list.set_selected_index(Some(IndexPath::default()), window, cx);
                }
                cx.notify();
            })
            .ok();
        });
        task.detach();
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(title.clone())
            .w(px(600.))
            .child(
                List::new(&list)
                    .search_placeholder(if scope == Scope::Workspace {
                        "Name, URL, method…"
                    } else {
                        "Find a request by name, collection or method…"
                    })
                    .h(px(300.)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match scope {
                        Scope::Comparison => "Enter adds to comparison",
                        _ if cfg!(target_os = "macos") => "Enter opens · ⌘Enter adds to comparison",
                        _ => "Enter opens · Ctrl+Enter adds to comparison",
                    }),
            )
            .when(list.read(cx).delegate().history_failed, |dialog| {
                dialog.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("History is unavailable."),
                )
            })
    });
}

fn open_target(
    workspace: &mut Workspace,
    target: Target,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match target {
        Target::Collection(origin) => {
            workspace.open_origin(&origin, window, cx);
        }
        Target::OpenTab(tab) => {
            if let Some(index) = workspace
                .tabs
                .iter()
                .position(|candidate| *candidate == tab)
            {
                workspace.activate(index, window, cx);
            }
        }
        Target::History(id) => {
            let Some(history) = workspace.history.clone() else {
                return;
            };
            let task = cx.background_spawn(async move { history.get(id) });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Some(entry)) = task.await else { return };
                this.update_in(cx, |workspace, window, cx| {
                    workspace.open_request(&entry.spec.url, &entry.spec, None, window, cx);
                })
                .ok();
            })
            .detach();
        }
    }
}
