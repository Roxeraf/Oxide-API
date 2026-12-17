//! Left sidebar: collections tree and history, with a filter.
//!
//! Rows are flattened on each render and drawn with a virtualized list, so
//! large collections and long histories cost only the visible rows.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    tab::{Tab, TabBar},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::{Collection, Folder, Item, SavedRequest};
use oxide_core::{Method, RequestSpec};
use oxide_storage::Outcome;

use crate::request_tab::{Origin, RequestTab};
use crate::style;
use crate::workspace::{SidebarMode, Workspace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Collection { cid: String },
    Folder { cid: String, path: Vec<usize> },
    Request { cid: String, path: Vec<usize> },
}

impl Target {
    pub fn cid(&self) -> &str {
        match self {
            Target::Collection { cid }
            | Target::Folder { cid, .. }
            | Target::Request { cid, .. } => cid,
        }
    }
    fn path(&self) -> &[usize] {
        match self {
            Target::Collection { .. } => &[],
            Target::Folder { path, .. } | Target::Request { path, .. } => path,
        }
    }
}

#[derive(Clone)]
pub enum RowKind {
    Tree(Target),
    History(i64),
}

#[derive(Clone)]
pub struct Row {
    depth: usize,
    kind: RowKind,
    label: SharedString,
    method: Option<SharedString>,
    detail: Option<(SharedString, Hsla)>,
    expanded: Option<bool>,
    request_id: Option<String>,
}

fn collapse_key(cid: &str, path: &[usize]) -> String {
    format!("{cid}:{path:?}")
}

fn matches(filter: &str, r: &SavedRequest) -> bool {
    filter.is_empty()
        || r.name.to_lowercase().contains(filter)
        || r.spec.url.to_lowercase().contains(filter)
        || r.spec.method.as_str().to_lowercase() == filter
}

fn subtree_matches(filter: &str, items: &[Item]) -> bool {
    items.iter().any(|i| match i {
        Item::Request(r) => matches(filter, r),
        Item::Folder(f) => {
            f.name.to_lowercase().contains(filter) || subtree_matches(filter, &f.items)
        }
    })
}

fn tree_rows(ws: &Workspace, filter: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    for c in &ws.collections {
        let name_hit = !filter.is_empty() && c.name.to_lowercase().contains(filter);
        let filter = if name_hit { "" } else { filter };
        if !filter.is_empty() && !subtree_matches(filter, &c.items) {
            continue;
        }
        let expanded = !filter.is_empty() || !ws.collapsed.contains(&collapse_key(&c.id, &[]));
        rows.push(Row {
            depth: 0,
            kind: RowKind::Tree(Target::Collection { cid: c.id.clone() }),
            label: c.name.clone().into(),
            method: None,
            detail: None,
            expanded: Some(expanded),
            request_id: None,
        });
        if expanded {
            item_rows(ws, c, &c.items, &mut Vec::new(), 1, filter, &mut rows);
        }
    }
    rows
}

fn item_rows(
    ws: &Workspace,
    c: &Collection,
    items: &[Item],
    path: &mut Vec<usize>,
    depth: usize,
    filter: &str,
    rows: &mut Vec<Row>,
) {
    for (ix, item) in items.iter().enumerate() {
        path.push(ix);
        match item {
            Item::Folder(f) => {
                let name_hit = !filter.is_empty() && f.name.to_lowercase().contains(filter);
                let sub_filter = if name_hit { "" } else { filter };
                if filter.is_empty() || name_hit || subtree_matches(filter, &f.items) {
                    let expanded =
                        !filter.is_empty() || !ws.collapsed.contains(&collapse_key(&c.id, path));
                    rows.push(Row {
                        depth,
                        kind: RowKind::Tree(Target::Folder {
                            cid: c.id.clone(),
                            path: path.clone(),
                        }),
                        label: f.name.clone().into(),
                        method: None,
                        detail: None,
                        expanded: Some(expanded),
                        request_id: None,
                    });
                    if expanded {
                        item_rows(ws, c, &f.items, path, depth + 1, sub_filter, rows);
                    }
                }
            }
            Item::Request(r) => {
                if matches(filter, r) {
                    rows.push(Row {
                        depth,
                        kind: RowKind::Tree(Target::Request {
                            cid: c.id.clone(),
                            path: path.clone(),
                        }),
                        label: r.name.clone().into(),
                        method: Some(r.spec.method.as_str().to_string().into()),
                        detail: None,
                        expanded: None,
                        request_id: Some(r.id.clone()),
                    });
                }
            }
        }
        path.pop();
    }
}

fn history_rows(ws: &Workspace, filter: &str, cx: &App) -> Vec<Row> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    ws.history_items
        .iter()
        .filter(|e| {
            filter.is_empty()
                || e.spec.url.to_lowercase().contains(filter)
                || e.spec.method.as_str().to_lowercase() == filter
        })
        .map(|e| {
            let (status, color) = match &e.outcome {
                Outcome::Response { status, .. } => {
                    (status.to_string(), style::status_color(*status, cx))
                }
                Outcome::Failed { .. } => ("ERR".to_string(), cx.theme().danger),
            };
            Row {
                depth: 0,
                kind: RowKind::History(e.id),
                label: e.spec.url.clone().into(),
                method: Some(e.spec.method.as_str().to_string().into()),
                detail: Some((format!("{status} · {}", ago(now - e.at_ms)).into(), color)),
                expanded: None,
                request_id: None,
            }
        })
        .collect()
}

pub(crate) fn ago(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

pub fn render(ws: &mut Workspace, _window: &mut Window, cx: &mut Context<Workspace>) -> AnyElement {
    let filter = ws.filter.read(cx).value().trim().to_lowercase();
    ws.sidebar_rows = match ws.sidebar_mode {
        SidebarMode::Collections => tree_rows(ws, &filter),
        SidebarMode::History => history_rows(ws, &filter, cx),
    };
    let theme = cx.theme().clone();
    let count = ws.sidebar_rows.len();
    let mode = ws.sidebar_mode;

    let navigation = TabBar::new("sidebar-mode")
        .segmented()
        .xsmall()
        .selected_index(usize::from(mode == SidebarMode::History))
        .child(Tab::new().label("Collections"))
        .child(Tab::new().label("History"))
        .on_click(cx.listener(|this, ix: &usize, _, cx| {
            this.sidebar_mode = if *ix == 0 {
                SidebarMode::Collections
            } else {
                SidebarMode::History
            };
            cx.notify();
        }));

    let tools = h_flex()
        .px_2()
        .pb_2()
        .gap_1()
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&ws.filter)
                    .aria_label("Filter collections or history")
                    .small()
                    .cleanable(true),
            ),
        )
        .when(mode == SidebarMode::Collections, |el| {
            el.child(
                Button::new("new-collection")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .accessibility_label("New collection")
                    .tooltip("New collection")
                    .on_click(cx.listener(|_, _, window, cx| {
                        let ws = cx.weak_entity();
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
                    })),
            )
            .child(
                Button::new("import")
                    .ghost()
                    .small()
                    .icon(IconName::Inbox)
                    .accessibility_label("Import collection or request")
                    .tooltip("Import Postman files or a cURL command")
                    .on_click(
                        cx.listener(|this, _, window, cx| crate::dialogs::import(this, window, cx)),
                    ),
            )
        })
        .when(
            mode == SidebarMode::History && !ws.history_items.is_empty(),
            |el| {
                el.child(
                    Button::new("clear-history")
                        .ghost()
                        .xsmall()
                        .label("Clear")
                        .tooltip("Delete all history entries")
                        .on_click(cx.listener(|_, _, window, cx| {
                            let ws = cx.weak_entity();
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
                        })),
                )
            },
        );

    let empty_text: Option<&str> = if count > 0 {
        None
    } else if ws.is_loading() {
        Some("Loading…")
    } else if !filter.is_empty() {
        Some("Nothing matches the filter.")
    } else if mode == SidebarMode::Collections {
        Some("No collections yet. Create one or drop a Postman file here.")
    } else if ws.history.is_none() {
        Some("History is off.")
    } else {
        Some("Sent requests appear here.")
    };

    v_flex()
        .size_full()
        .bg(theme.sidebar)
        .border_r_1()
        .border_color(theme.border)
        .child(div().p_2().child(navigation))
        .child(tools)
        .when(
            ws.store_warning.is_some() && mode == SidebarMode::Collections,
            |el| {
                el.child(
                    div()
                        .px_3()
                        .pb_2()
                        .text_xs()
                        .text_color(theme.warning)
                        .child("Credential store unavailable. Secrets stay in this session."),
                )
            },
        )
        .child(match empty_text {
            Some(text) => div()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element(),
            None => uniform_list("sidebar-rows", count, cx.processor(render_rows))
                .track_scroll(&ws.sidebar_scroll)
                .flex_1()
                .into_any_element(),
        })
        .into_any_element()
}

fn render_rows(
    this: &mut Workspace,
    range: std::ops::Range<usize>,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    let theme = cx.theme().clone();
    let ws = cx.weak_entity();
    let active_origin = this
        .active_tab()
        .and_then(|tab| tab.read(cx).origin.as_ref());
    range
        .filter_map(|ix| this.sidebar_rows.get(ix).cloned().map(|row| (ix, row)))
        .map(|(ix, row)| {
            let kind = row.kind.clone();
            let click_kind = row.kind.clone();
            let key_kind = row.kind.clone();
            let selected = match (&row.kind, row.request_id.as_deref(), active_origin) {
                (RowKind::Tree(Target::Request { cid, .. }), Some(id), Some(origin)) => {
                    cid == &origin.collection_id && id == origin.request_id
                }
                _ => false,
            };
            let full_label = row.label.clone();
            let accessible_name = match &row.method {
                Some(method) => format!("{method} {full_label}"),
                None => full_label.to_string(),
            };
            let icon = match &row.kind {
                RowKind::Tree(Target::Collection { .. }) => Some(IconName::Folder),
                RowKind::Tree(Target::Folder { .. }) if row.expanded == Some(true) => {
                    Some(IconName::FolderOpen)
                }
                RowKind::Tree(Target::Folder { .. }) => Some(IconName::FolderClosed),
                _ => None,
            };
            let el = h_flex()
                .id(("row", ix))
                .relative()
                .w_full()
                .h(style::SIDEBAR_ROW_HEIGHT)
                .pl(px(8. + row.depth as f32 * 12.))
                .pr_2()
                .gap_1p5()
                .border_1()
                .border_color(transparent_black())
                .text_size(px(12.))
                .cursor_pointer()
                .tab_index(0)
                .role(if row.expanded.is_some() {
                    Role::Button
                } else {
                    Role::ListItem
                })
                .aria_label(accessible_name)
                .focus_visible(|s| s.border_color(theme.ring))
                .tooltip(move |window, cx| Tooltip::new(full_label.clone()).build(window, cx))
                .when(row.request_id.is_some(), |el| el.aria_selected(selected))
                .when(selected, |el| {
                    el.bg(theme.list_active).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_1()
                            .bottom_1()
                            .w(px(2.))
                            .bg(theme.ring),
                    )
                })
                .when(!selected, |el| el.hover(|s| s.bg(theme.sidebar_accent)))
                .when_some(row.expanded, |el, open| {
                    let collection = match &row.kind {
                        RowKind::Tree(Target::Collection { cid }) => Some(cid.clone()),
                        _ => None,
                    };
                    if let Some(cid) = collection {
                        return el.child(
                            Button::new(("toggle-collection", ix))
                                .ghost()
                                .xsmall()
                                .icon(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .accessibility_label(if open {
                                    "Collapse collection"
                                } else {
                                    "Expand collection"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_tree(&Target::Collection { cid: cid.clone() }, cx);
                                })),
                        );
                    }
                    el.aria_expanded(open).child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(12.))
                        .text_color(theme.muted_foreground),
                    )
                })
                .when_some(icon, |el, icon| {
                    el.child(
                        Icon::new(icon)
                            .size(px(14.))
                            .text_color(theme.muted_foreground),
                    )
                })
                .when_some(row.method.clone(), |el, method| {
                    let short = match method.as_ref() {
                        "DELETE" => "DEL",
                        "OPTIONS" => "OPT",
                        "PATCH" => "PTCH",
                        "CONNECT" => "CONN",
                        name => name,
                    };
                    el.child(
                        div().w(px(34.)).flex_none().overflow_hidden().child(
                            div()
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(style::method_color(&method, cx))
                                .truncate()
                                .child(short.to_owned()),
                        ),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(
                            selected
                                || matches!(row.kind, RowKind::Tree(Target::Collection { .. })),
                            |el| el.font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(row.label.clone()),
                )
                .when_some(row.detail.clone(), |el, (text, color)| {
                    el.child(div().flex_none().text_color(color).child(text))
                })
                .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.row_clicked(&key_kind, window, cx);
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.row_clicked(&click_kind, window, cx)
                }));
            let ws = ws.clone();
            el.context_menu(move |menu, window, cx| row_menu(menu, &ws, &kind, window, cx))
                .into_any_element()
        })
        .collect()
}

fn row_menu(
    menu: PopupMenu,
    ws: &WeakEntity<Workspace>,
    kind: &RowKind,
    _window: &mut Window,
    _cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let item = |label: &str, ws: &WeakEntity<Workspace>, kind: &RowKind, action: MenuAction| {
        let ws = ws.clone();
        let kind = kind.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, window, cx| {
            ws.update(cx, |this, cx| this.menu_action(&kind, action, window, cx))
                .ok();
        })
    };
    match kind {
        RowKind::History(_) => menu
            .item(item("Open", ws, kind, MenuAction::Open))
            .item(item("Copy as cURL", ws, kind, MenuAction::CopyCurl))
            .separator()
            .item(item(
                "Use response as reference",
                ws,
                kind,
                MenuAction::Reference,
            ))
            .item(item("Delete entry", ws, kind, MenuAction::Delete)),
        RowKind::Tree(Target::Request { .. }) => menu
            .item(item("Open", ws, kind, MenuAction::Open))
            .item(item("Copy as cURL", ws, kind, MenuAction::CopyCurl))
            .separator()
            .item(item("Rename…", ws, kind, MenuAction::Rename))
            .item(item("Duplicate", ws, kind, MenuAction::Duplicate))
            .item(item("Move to…", ws, kind, MenuAction::Move))
            .separator()
            .item(item("Delete", ws, kind, MenuAction::Delete)),
        RowKind::Tree(Target::Folder { .. }) => menu
            .item(item("New request", ws, kind, MenuAction::NewRequest))
            .item(item("New folder…", ws, kind, MenuAction::NewFolder))
            .item(item(
                "Settings (auth, docs)…",
                ws,
                kind,
                MenuAction::Settings,
            ))
            .item(item("Export to Postman…", ws, kind, MenuAction::Export))
            .separator()
            .item(item("Rename…", ws, kind, MenuAction::Rename))
            .item(item("Duplicate", ws, kind, MenuAction::Duplicate))
            .item(item("Move to…", ws, kind, MenuAction::Move))
            .separator()
            .item(item("Delete", ws, kind, MenuAction::Delete)),
        RowKind::Tree(Target::Collection { .. }) => menu
            .item(item("New request", ws, kind, MenuAction::NewRequest))
            .item(item("New folder…", ws, kind, MenuAction::NewFolder))
            .item(item("Variables…", ws, kind, MenuAction::Variables))
            .item(item(
                "Settings (auth, docs)…",
                ws,
                kind,
                MenuAction::Settings,
            ))
            .item(item("Export to Postman…", ws, kind, MenuAction::Export))
            .separator()
            .item(item("Rename…", ws, kind, MenuAction::Rename))
            .item(item("Duplicate", ws, kind, MenuAction::Duplicate))
            .item(item("Show files", ws, kind, MenuAction::Reveal))
            .separator()
            .item(item("Delete", ws, kind, MenuAction::Delete)),
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MenuAction {
    Open,
    CopyCurl,
    Rename,
    Duplicate,
    Move,
    Delete,
    NewRequest,
    NewFolder,
    Variables,
    Reference,
    Settings,
    Export,
    Reveal,
}

impl Workspace {
    fn row_clicked(&mut self, kind: &RowKind, window: &mut Window, cx: &mut Context<Self>) {
        match kind {
            RowKind::Tree(Target::Request { .. }) | RowKind::History(_) => {
                self.menu_action(kind, MenuAction::Open, window, cx)
            }
            RowKind::Tree(t @ Target::Collection { .. }) => {
                crate::dialogs::item_settings(self, t.clone(), window, cx);
            }
            RowKind::Tree(t) => self.toggle_tree(t, cx),
        }
    }

    fn toggle_tree(&mut self, target: &Target, cx: &mut Context<Self>) {
        let key = collapse_key(target.cid(), target.path());
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        cx.notify();
    }

    fn request_at(&self, cid: &str, path: &[usize]) -> Option<&SavedRequest> {
        match self.collections.iter().find(|c| c.id == cid)?.item(path)? {
            Item::Request(r) => Some(r),
            Item::Folder(_) => None,
        }
    }

    fn spec_for(&self, kind: &RowKind) -> Option<(String, RequestSpec, Option<Origin>)> {
        match kind {
            RowKind::History(id) => {
                let e = self.history_items.iter().find(|e| e.id == *id)?;
                Some((e.spec.url.clone(), e.spec.clone(), None))
            }
            RowKind::Tree(Target::Request { cid, path }) => {
                let r = self.request_at(cid, path)?;
                Some((
                    r.name.clone(),
                    r.spec.clone(),
                    Some(Origin {
                        collection_id: cid.clone(),
                        request_id: r.id.clone(),
                    }),
                ))
            }
            RowKind::Tree(_) => None,
        }
    }

    pub fn menu_action(
        &mut self,
        kind: &RowKind,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            MenuAction::Open => {
                if let Some((name, spec, origin)) = self.spec_for(kind) {
                    self.open_request(&name, &spec, origin, window, cx);
                }
            }
            MenuAction::CopyCurl => {
                if let Some((_, mut spec, origin)) = self.spec_for(kind) {
                    if let Some(o) = origin
                        && let Some(auth) = self
                            .collections
                            .iter()
                            .find(|c| c.id == o.collection_id)
                            .and_then(|c| c.effective_auth(&o.request_id))
                    {
                        spec.auth = auth;
                    }
                    cx.write_to_clipboard(ClipboardItem::new_string(oxide_core::curl::export(
                        &spec,
                    )));
                    self.toast(
                        "Copied as cURL ({{variables}} are not resolved)",
                        window,
                        cx,
                    );
                }
            }
            MenuAction::Delete => match kind {
                RowKind::History(id) => self.delete_history(Some(*id), cx),
                RowKind::Tree(t) => self.confirm_delete(t.clone(), window, cx),
            },
            MenuAction::NewRequest => {
                let RowKind::Tree(t) = kind else { return };
                let request = SavedRequest::new("New request", RequestSpec::new(Method::Get, ""));
                let origin = Origin {
                    collection_id: t.cid().to_string(),
                    request_id: request.id.clone(),
                };
                let spec = request.spec.clone();
                let path = t.path().to_vec();
                let Some(items) = self
                    .collection_mut(t.cid())
                    .and_then(|c| c.children_mut(&path))
                else {
                    return;
                };
                items.push(Item::Request(request));
                self.collapsed.remove(&collapse_key(t.cid(), &path));
                self.persist_collection(t.cid(), window, cx);
                self.open_request("New request", &spec, Some(origin), window, cx);
                if let Some(tab) = self.active_tab() {
                    RequestTab::focus_url(tab, window, cx);
                }
            }
            MenuAction::NewFolder => {
                let RowKind::Tree(t) = kind else { return };
                let t = t.clone();
                let ws = cx.entity().downgrade();
                crate::dialogs::prompt_name(
                    window,
                    cx,
                    "New folder",
                    "New folder",
                    "Create",
                    move |name, window, cx| {
                        ws.update(cx, |this, cx| {
                            let path = t.path().to_vec();
                            if let Some(items) = this
                                .collection_mut(t.cid())
                                .and_then(|c| c.children_mut(&path))
                            {
                                items.push(Item::Folder(Folder::new(name)));
                                this.collapsed.remove(&collapse_key(t.cid(), &path));
                                this.persist_collection(t.cid(), window, cx);
                                cx.notify();
                            }
                        })
                        .ok();
                    },
                );
            }
            MenuAction::Rename => {
                let RowKind::Tree(t) = kind else { return };
                let current = match t {
                    Target::Collection { cid } => self
                        .collections
                        .iter()
                        .find(|c| &c.id == cid)
                        .map(|c| c.name.clone()),
                    _ => self
                        .collections
                        .iter()
                        .find(|c| c.id == t.cid())
                        .and_then(|c| c.item(t.path()))
                        .map(|i| i.name().to_string()),
                };
                let Some(current) = current else { return };
                let t = t.clone();
                let ws = cx.entity().downgrade();
                crate::dialogs::prompt_name(
                    window,
                    cx,
                    "Rename",
                    &current,
                    "Rename",
                    move |name, window, cx| {
                        ws.update(cx, |this, cx| this.rename(&t, name, window, cx))
                            .ok();
                    },
                );
            }
            MenuAction::Duplicate => {
                let RowKind::Tree(t) = kind else { return };
                self.duplicate(t, window, cx);
            }
            MenuAction::Move => {
                let RowKind::Tree(t) = kind else { return };
                crate::dialogs::move_item(self, t.clone(), window, cx);
            }
            MenuAction::Reference => {
                if let RowKind::History(id) = kind {
                    self.set_reference(*id, window, cx);
                }
            }
            MenuAction::Variables => {
                let RowKind::Tree(t) = kind else { return };
                let cid = t.cid().to_string();
                crate::dialogs::collection_variables(self, &cid, window, cx);
            }
            MenuAction::Settings => {
                let RowKind::Tree(t) = kind else { return };
                crate::dialogs::item_settings(self, t.clone(), window, cx);
            }
            MenuAction::Export => {
                let RowKind::Tree(t) = kind else { return };
                let cid = t.cid().to_string();
                let path = t.path().to_vec();
                crate::dialogs::export_collection(self, &cid, &path, window, cx);
            }
            MenuAction::Reveal => {
                if let Some(files) = &self.files {
                    cx.reveal_path(&files.collections_dir());
                }
            }
        }
    }

    pub(crate) fn apply_item_settings(
        &mut self,
        t: &Target,
        auth: oxide_core::Auth,
        description: String,
        variables: Option<Vec<oxide_core::collection::EnvVar>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(c) = self.collection_mut(t.cid()) else {
            return;
        };
        match t {
            Target::Collection { .. } => {
                // A collection has nothing to inherit from.
                c.auth = match auth {
                    oxide_core::Auth::Inherit => oxide_core::Auth::None,
                    a => a,
                };
                c.description = description;
                if let Some(vars) = variables {
                    c.variables = vars;
                }
            }
            Target::Folder { path, .. } => match c.item_mut(path) {
                Some(Item::Folder(f)) => {
                    f.auth = auth;
                    f.description = description;
                }
                _ => return,
            },
            Target::Request { .. } => return,
        }
        self.persist_collection(t.cid(), window, cx);
        self.refresh_all_tab_contexts(cx);
        self.refresh_variable_previews(cx);
        cx.notify();
    }

    fn rename(&mut self, t: &Target, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.collection_mut(t.cid()) else {
            return;
        };
        let mut renamed_request = None;
        match t {
            Target::Collection { .. } => c.name = name.clone(),
            _ => match c.item_mut(t.path()) {
                Some(Item::Folder(f)) => f.name = name.clone(),
                Some(Item::Request(r)) => {
                    r.name = name.clone();
                    renamed_request = Some(r.id.clone());
                }
                None => return,
            },
        }
        if let Some(id) = renamed_request {
            for tab in &self.tabs {
                if tab
                    .read(cx)
                    .origin
                    .as_ref()
                    .is_some_and(|o| o.request_id == id)
                {
                    tab.update(cx, |t, cx| {
                        t.name = name.clone().into();
                        cx.notify();
                    });
                }
            }
        }
        self.collections.sort_by_key(|c| c.name.to_lowercase());
        self.persist_collection(t.cid(), window, cx);
        cx.notify();
    }

    fn duplicate(&mut self, t: &Target, window: &mut Window, cx: &mut Context<Self>) {
        match t {
            Target::Collection { cid } => {
                let Some(c) = self.collections.iter().find(|c| &c.id == cid) else {
                    return;
                };
                let mut copy = Collection::new(format!("{} copy", c.name));
                copy.items = c.items.iter().map(Item::duplicate).collect();
                self.add_collection(copy, window, cx);
            }
            _ => {
                let Some((last, parent)) = t.path().split_last() else {
                    return;
                };
                let Some(items) = self
                    .collection_mut(t.cid())
                    .and_then(|c| c.children_mut(parent))
                else {
                    return;
                };
                let Some(mut copy) = items.get(*last).map(Item::duplicate) else {
                    return;
                };
                match &mut copy {
                    Item::Request(r) => r.name = format!("{} copy", r.name),
                    Item::Folder(f) => f.name = format!("{} copy", f.name),
                }
                items.insert(last + 1, copy);
                self.persist_collection(t.cid(), window, cx);
                cx.notify();
            }
        }
    }

    fn confirm_delete(&mut self, t: Target, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.collections.iter().find(|c| c.id == t.cid()) else {
            return;
        };
        let (what, detail) = match &t {
            Target::Collection { .. } => (
                format!("Delete collection \"{}\"?", c.name),
                format!(
                    "Its {} request(s) and their saved secrets are deleted from this computer.",
                    c.request_count()
                ),
            ),
            _ => match c.item(t.path()) {
                Some(Item::Folder(f)) => (
                    format!("Delete folder \"{}\"?", f.name),
                    "The folder and everything in it is deleted.".to_string(),
                ),
                Some(Item::Request(r)) => (
                    format!("Delete \"{}\"?", r.name),
                    "The request is deleted.".to_string(),
                ),
                None => return,
            },
        };
        let ws = cx.entity().downgrade();
        crate::dialogs::confirm(window, cx, what, detail, "Delete", move |window, cx| {
            ws.update(cx, |this, cx| this.delete(&t, window, cx)).ok();
        });
    }

    fn delete(&mut self, t: &Target, window: &mut Window, cx: &mut Context<Self>) {
        let mut removed_ids = Vec::new();
        match t {
            Target::Collection { cid } => {
                let Some(ix) = self.collections.iter().position(|c| &c.id == cid) else {
                    return;
                };
                let c = self.collections.remove(ix);
                c.for_each_request(|_, r| removed_ids.push(r.id.clone()));
                self.delete_collection_files(c, cx);
            }
            _ => {
                let Some(c) = self.collection_mut(t.cid()) else {
                    return;
                };
                let Some(item) = c.remove(t.path()) else {
                    return;
                };
                let mut tmp = Collection::new("");
                tmp.items.push(item);
                tmp.for_each_request(|_, r| removed_ids.push(r.id.clone()));
                self.persist_collection(t.cid(), window, cx);
                self.forget_request_secrets(removed_ids.clone(), cx);
            }
        }
        // Open tabs of deleted requests become unsaved drafts.
        for tab in &self.tabs {
            if tab
                .read(cx)
                .origin
                .as_ref()
                .is_some_and(|o| removed_ids.contains(&o.request_id))
            {
                tab.update(cx, |t, cx| {
                    t.origin = None;
                    t.dirty = true;
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    /// Moves an item into the folder `to` (empty path = collection root) of collection `to_cid`.
    pub(crate) fn move_to(
        &mut self,
        t: &Target,
        to_cid: &str,
        to: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if t.cid() == to_cid && to.starts_with(t.path()) {
            return; // into itself
        }
        let Some(item) = self
            .collection_mut(t.cid())
            .and_then(|c| c.remove(t.path()))
        else {
            return;
        };
        // Removing may shift the target path when both are in the same collection.
        let mut to = to.to_vec();
        if t.cid() == to_cid {
            let (last, parent) = t.path().split_last().expect("items have a path");
            if to.len() > parent.len() && to.starts_with(parent) && to[parent.len()] > *last {
                to[parent.len()] -= 1;
            }
        }
        let mut moved_ids = Vec::new();
        let mut tmp = Collection::new("");
        tmp.items.push(item);
        tmp.for_each_request(|_, r| moved_ids.push(r.id.clone()));
        let item = tmp.items.pop().expect("just pushed");
        match self
            .collection_mut(to_cid)
            .and_then(|c| c.children_mut(&to))
        {
            Some(items) => items.push(item),
            None => return,
        }
        for tab in &self.tabs {
            tab.update(cx, |tab, _| {
                if let Some(o) = &mut tab.origin
                    && moved_ids.contains(&o.request_id)
                {
                    o.collection_id = to_cid.to_string();
                }
            });
        }
        self.persist_collection(t.cid(), window, cx);
        if t.cid() != to_cid {
            self.persist_collection(to_cid, window, cx);
        }
        cx.notify();
    }
}
