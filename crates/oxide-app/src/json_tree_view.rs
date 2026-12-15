//! Collapsible JSON tree for responses, virtualized over the visible rows.
//!
//! The tree index ([`JsonTree`]) is built on a background thread; this view only
//! keeps the set of expanded nodes and the flattened list of visible rows.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::json_tree::{JsonKind, JsonTree, NodeId};

use crate::style::MONO;

/// Scalar values longer than this are cut in the row (Copy value copies all).
const MAX_PREVIEW: usize = 300;
/// "Expand all" is offered only for subtrees up to this many nodes.
const MAX_EXPAND_ALL: usize = 20_000;

#[derive(Clone, Copy)]
struct Row {
    id: NodeId,
    depth: u16,
    /// Position in the parent array (array elements have no key).
    index: u32,
}

pub struct JsonTreeView {
    tree: Arc<JsonTree>,
    expanded: HashSet<NodeId>,
    rows: Vec<Row>,
    selected: Option<NodeId>,
    scroll: UniformListScrollHandle,
}

impl JsonTreeView {
    pub fn new(tree: Arc<JsonTree>) -> Self {
        let mut expanded = HashSet::new();
        let root = tree.root();
        expanded.insert(root);
        // Open the first level when it is small, so the structure is visible at once.
        if tree.node(root).child_count <= 50 {
            for c in tree.children(root) {
                if tree.is_container(c) && tree.node(c).child_count <= 50 {
                    expanded.insert(c);
                }
            }
        }
        let mut view = Self {
            tree,
            expanded,
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
        };
        view.rebuild();
        view
    }

    /// Recomputes the visible rows (depth-first over expanded nodes).
    fn rebuild(&mut self) {
        self.rows.clear();
        let tree = &self.tree;
        let mut stack = vec![Row {
            id: tree.root(),
            depth: 0,
            index: 0,
        }];
        while let Some(row) = stack.pop() {
            self.rows.push(row);
            if self.expanded.contains(&row.id) {
                let children: Vec<NodeId> = tree.children(row.id).collect();
                for (i, c) in children.into_iter().enumerate().rev() {
                    stack.push(Row {
                        id: c,
                        depth: row.depth.saturating_add(1),
                        index: i as u32,
                    });
                }
            }
        }
    }

    fn toggle(&mut self, id: NodeId, cx: &mut Context<Self>) {
        if !self.tree.is_container(id) || self.tree.node(id).child_count == 0 {
            return;
        }
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.rebuild();
        cx.notify();
    }

    fn subtree_size(&self, id: NodeId, limit: usize) -> usize {
        let mut count = 0;
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            count += 1;
            if count > limit {
                break;
            }
            stack.extend(self.tree.children(n));
        }
        count
    }

    fn expand_all(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            if self.tree.is_container(n) {
                self.expanded.insert(n);
                stack.extend(self.tree.children(n));
            }
        }
        self.rebuild();
        cx.notify();
    }

    fn collapse_all(&mut self, id: NodeId, cx: &mut Context<Self>) {
        let mut stack = vec![id];
        while let Some(n) = stack.pop() {
            if self.expanded.remove(&n) {
                stack.extend(self.tree.children(n));
            }
        }
        self.rebuild();
        cx.notify();
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = cx.theme();
        let dark = theme.is_dark();
        let l = if dark { 0.68 } else { 0.38 };
        let key_color = hsla(210. / 360., 0.6, l, 1.);
        let string_color = hsla(145. / 360., 0.45, l, 1.);
        let number_color = hsla(32. / 360., 0.8, l, 1.);
        let literal_color = hsla(275. / 360., 0.45, l, 1.);
        let muted = theme.muted_foreground;
        let selected_bg = theme.accent;
        let hover_bg = theme.secondary;
        let view = cx.entity().downgrade();

        range
            .filter_map(|ix| self.rows.get(ix).copied().map(|r| (ix, r)))
            .map(|(ix, row)| {
                let tree = &self.tree;
                let node = tree.node(row.id);
                let is_root = row.id == tree.root();
                let open = self.expanded.contains(&row.id);
                let (key, key_is_index): (SharedString, bool) = if is_root {
                    ("$".into(), true)
                } else {
                    match tree.key(row.id) {
                        Some(k) => (k.to_string().into(), false),
                        None => (row.index.to_string().into(), true),
                    }
                };
                let (value, color): (SharedString, Hsla) = match node.kind {
                    JsonKind::Object if node.child_count == 0 => ("{}".into(), muted),
                    JsonKind::Array if node.child_count == 0 => ("[]".into(), muted),
                    JsonKind::Object => (
                        format!(
                            "{{…}} {} {}",
                            node.child_count,
                            if node.child_count == 1 { "key" } else { "keys" }
                        )
                        .into(),
                        muted,
                    ),
                    JsonKind::Array => (
                        format!(
                            "[…] {} {}",
                            node.child_count,
                            if node.child_count == 1 {
                                "item"
                            } else {
                                "items"
                            }
                        )
                        .into(),
                        muted,
                    ),
                    kind => {
                        let raw = tree.raw(row.id);
                        let shown = if raw.len() > MAX_PREVIEW {
                            let mut cut = MAX_PREVIEW;
                            while !raw.is_char_boundary(cut) {
                                cut -= 1;
                            }
                            format!("{}…", &raw[..cut])
                        } else {
                            raw.to_string()
                        };
                        let color = match kind {
                            JsonKind::String => string_color,
                            JsonKind::Number => number_color,
                            _ => literal_color,
                        };
                        (shown.into(), color)
                    }
                };
                let container = tree.is_container(row.id) && node.child_count > 0;
                let id = row.id;
                let el = div()
                    .id(("json-row", ix))
                    .flex()
                    .items_center()
                    .h(px(20.))
                    .pl(px(6. + row.depth as f32 * 16.))
                    .pr_2()
                    .gap_1()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(self.selected == Some(id), |el| el.bg(selected_bg))
                    .hover(|s| s.bg(hover_bg))
                    .child(
                        div()
                            .w(px(12.))
                            .flex_none()
                            .text_color(muted)
                            .when(container, |el| el.child(if open { "▾" } else { "▸" })),
                    )
                    .child(
                        div()
                            .text_color(if key_is_index { muted } else { key_color })
                            .child(key),
                    )
                    .child(div().text_color(muted).child(":"))
                    .child(div().text_color(color).child(value))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(id);
                        this.toggle(id, cx);
                        cx.notify();
                    }));
                let view = view.clone();
                el.context_menu(move |menu, _, cx| row_menu(menu, &view, id, cx))
                    .into_any_element()
            })
            .collect()
    }
}

fn row_menu(
    menu: PopupMenu,
    view: &WeakEntity<JsonTreeView>,
    id: NodeId,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(this) = view.upgrade() else {
        return menu;
    };
    let this = this.read(cx);
    let container = this.tree.is_container(id);
    let can_expand_all = container && this.subtree_size(id, MAX_EXPAND_ALL) <= MAX_EXPAND_ALL;
    let action = |label: &str, f: fn(&mut JsonTreeView, NodeId, &mut Context<JsonTreeView>)| {
        let view = view.clone();
        PopupMenuItem::new(label.to_string()).on_click(move |_, _, cx| {
            view.update(cx, |this, cx| f(this, id, cx)).ok();
        })
    };
    menu.item(action("Copy value", |this, id, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(this.tree.copy_text(id)));
    }))
    .item(action("Copy path", |this, id, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(this.tree.path(id)));
    }))
    .when(container, |menu| {
        menu.separator()
            .when(can_expand_all, |menu| {
                menu.item(action("Expand all", |this, id, cx| this.expand_all(id, cx)))
            })
            .item(action("Collapse all", |this, id, cx| {
                this.collapse_all(id, cx)
            }))
    })
}

impl Render for JsonTreeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .font_family(MONO)
            .text_size(px(13.))
            .child(
                uniform_list(
                    "json-tree",
                    self.rows.len(),
                    cx.processor(Self::render_rows),
                )
                .track_scroll(&self.scroll)
                .size_full()
                .py_1(),
            )
    }
}
