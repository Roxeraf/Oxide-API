//! Key-value table for query parameters, headers and form fields: one row per
//! entry with an enabled checkbox, a trailing empty row that grows the table,
//! suggestions (header names, typical values, `{{variables}}`) and a bulk
//! text mode in the same line format the editors used before.

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState, Paste},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{FormField, KeyValue};

use crate::auth_editor::VarsFn;
use crate::kv_suggest::{self, Suggestion};

actions!(kv_table, [SuggestUp, SuggestDown, Dismiss, Complete]);

const CELL_CONTEXT: &str = "KvCell";
const ROW_H: f32 = 28.;
const HEAD_H: f32 = 24.;

/// Keys that act on the suggestion list (or move between rows) while a
/// table cell has focus. Registered after the component library's own
/// bindings, so they take precedence inside a cell.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("KvCell > Input");
    cx.bind_keys([
        KeyBinding::new("up", SuggestUp, ctx),
        KeyBinding::new("down", SuggestDown, ctx),
        KeyBinding::new("escape", Dismiss, ctx),
        KeyBinding::new("ctrl-space", Complete, ctx),
    ]);
}

/// What the table edits; decides the text format, placeholders and suggestions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KvKind {
    Query,
    Header,
    Form,
    Multipart,
}

impl KvKind {
    fn noun(self) -> &'static str {
        match self {
            KvKind::Query => "Parameter",
            KvKind::Header => "Header",
            KvKind::Form | KvKind::Multipart => "Field",
        }
    }

    fn bulk_hint(self) -> &'static str {
        match self {
            KvKind::Query => "One per line: name=value. Lines starting with # are disabled.",
            KvKind::Header => "One per line: Name: value. Lines starting with # are disabled.",
            KvKind::Form => "One per line: name=value. Lines starting with # are disabled.",
            KvKind::Multipart => {
                "One per line: name=value, or name=@/path for a file (\\@ for a literal @). \
                 Lines starting with # are disabled."
            }
        }
    }
}

/// Emitted whenever an entry changes.
pub struct KvEdited;

/// One entry, independent of the target type.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Entry {
    pub name: String,
    pub value: String,
    pub enabled: bool,
    pub file: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Value,
}

struct Row {
    id: u64,
    enabled: bool,
    /// Multipart only: the value is a file path.
    file: bool,
    name: Entity<InputState>,
    value: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

/// What accepting a suggestion replaces.
enum Replace {
    Whole,
    /// Byte range of an unfinished `{{name` in the value.
    Variable {
        start: usize,
        end: usize,
    },
}

struct Popup {
    row: u64,
    col: Col,
    items: Vec<Suggestion>,
    selected: usize,
    replace: Replace,
}

pub struct KvTable {
    kind: KvKind,
    hint: &'static str,
    rows: Vec<Row>,
    next_id: u64,
    vars: Option<VarsFn>,
    popup: Option<Popup>,
    bulk: bool,
    bulk_editor: Entity<EditorState>,
    bulk_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<KvEdited> for KvTable {}

impl KvTable {
    /// `hint` is the muted line above the table.
    pub fn new(
        kind: KvKind,
        hint: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let bulk_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .placeholder(kind.bulk_hint())
        });
        let sub = cx.subscribe(&bulk_editor, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.emit(KvEdited);
            }
        });
        let mut this = Self {
            kind,
            hint,
            rows: Vec::new(),
            next_id: 0,
            vars: None,
            popup: None,
            bulk: false,
            bulk_editor,
            bulk_error: None,
            _subscriptions: vec![sub],
        };
        this.ensure_trailing_row(window, cx);
        this
    }

    pub fn set_vars(&mut self, vars: VarsFn) {
        self.vars = Some(vars);
    }

    pub fn load_kv(&mut self, list: &[KeyValue], window: &mut Window, cx: &mut Context<Self>) {
        let entries: Vec<Entry> = list
            .iter()
            .map(|kv| Entry {
                name: kv.name.clone(),
                value: kv.value.clone(),
                enabled: kv.enabled,
                file: false,
            })
            .collect();
        self.load(&entries, window, cx);
    }

    pub fn load_form(&mut self, list: &[FormField], window: &mut Window, cx: &mut Context<Self>) {
        let entries: Vec<Entry> = list
            .iter()
            .map(|f| Entry {
                name: f.name.clone(),
                value: f.value.clone(),
                enabled: f.enabled,
                file: f.file,
            })
            .collect();
        self.load(&entries, window, cx);
    }

    /// Replaces all entries (no `KvEdited`). Keeps the table/bulk mode.
    pub fn load(&mut self, entries: &[Entry], window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        self.bulk_error = None;
        self.rows.clear();
        for e in entries {
            let row = self.new_row(e, window, cx);
            self.rows.push(row);
        }
        self.ensure_trailing_row(window, cx);
        if self.bulk {
            let text = format_entries(self.kind, entries);
            self.bulk_editor
                .update(cx, |e, cx| e.set_value(text, window, cx));
        }
        cx.notify();
    }

    pub fn kv(&self, cx: &App) -> Result<Vec<KeyValue>, String> {
        Ok(self
            .entries(cx)?
            .into_iter()
            .map(|e| KeyValue {
                name: e.name,
                value: e.value,
                enabled: e.enabled,
            })
            .collect())
    }

    pub fn form(&self, cx: &App) -> Result<Vec<FormField>, String> {
        Ok(self
            .entries(cx)?
            .into_iter()
            .map(|e| {
                let mut f = if e.file {
                    FormField::file(e.name, e.value)
                } else {
                    FormField::text(e.name, e.value)
                };
                f.enabled = e.enabled;
                f
            })
            .collect())
    }

    /// The entries, validated. In bulk mode the text is parsed.
    pub fn entries(&self, cx: &App) -> Result<Vec<Entry>, String> {
        if self.bulk {
            return parse_entries(self.kind, &self.bulk_editor.read(cx).value());
        }
        let mut out = Vec::new();
        for (ix, row) in self.rows.iter().enumerate() {
            let name = row.name.read(cx).value().trim().to_string();
            let value = row.value.read(cx).value().to_string();
            if name.is_empty() && value.trim().is_empty() {
                continue;
            }
            let noun = self.kind.noun();
            if name.is_empty() {
                return Err(format!("{noun} row {}: the name is empty", ix + 1));
            }
            if self.kind == KvKind::Header && !is_token(&name) {
                return Err(format!(
                    "Header row {}: \"{name}\" is not a valid header name (no spaces or separators)",
                    ix + 1
                ));
            }
            let value = match self.kind {
                KvKind::Header => value.trim().to_string(),
                _ if row.file => value.trim().to_string(),
                _ => value,
            };
            out.push(Entry {
                name,
                value,
                enabled: row.enabled,
                file: row.file,
            });
        }
        Ok(out)
    }

    pub fn is_empty(&self, cx: &App) -> bool {
        self.entries(cx).map(|e| e.is_empty()).unwrap_or(false)
    }

    fn new_row(&mut self, e: &Entry, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let id = self.next_id;
        self.next_id += 1;
        let noun = self.kind.noun();
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(noun)
                .default_value(e.name.clone())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(value_placeholder(e.file))
                .default_value(e.value.clone())
        });
        let s1 = cx.subscribe_in(
            &name,
            window,
            move |this, _, ev: &InputEvent, window, cx| {
                this.on_input(id, Col::Name, ev, window, cx)
            },
        );
        let s2 = cx.subscribe_in(
            &value,
            window,
            move |this, _, ev: &InputEvent, window, cx| {
                this.on_input(id, Col::Value, ev, window, cx)
            },
        );
        Row {
            id,
            enabled: e.enabled || (e.name.is_empty() && e.value.is_empty()),
            file: e.file,
            name,
            value,
            _subscriptions: [s1, s2],
        }
    }

    /// Keeps exactly one empty row at the end.
    fn ensure_trailing_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needs = match self.rows.last() {
            None => true,
            Some(r) => !row_is_blank(r, cx),
        };
        if needs {
            let row = self.new_row(&Entry::default(), window, cx);
            self.rows.push(row);
        }
    }

    fn row_ix(&self, id: u64) -> Option<usize> {
        self.rows.iter().position(|r| r.id == id)
    }

    fn input(&self, id: u64, col: Col) -> Option<&Entity<InputState>> {
        let row = self.rows.iter().find(|r| r.id == id)?;
        Some(match col {
            Col::Name => &row.name,
            Col::Value => &row.value,
        })
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        if !self.bulk {
            self.bulk_error = None;
        }
        cx.emit(KvEdited);
        cx.notify();
    }

    fn on_input(
        &mut self,
        id: u64,
        col: Col,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::Change => {
                self.ensure_trailing_row(window, cx);
                self.update_popup(id, col, false, cx);
                self.edited(cx);
            }
            InputEvent::Focus => {
                if self
                    .popup
                    .as_ref()
                    .is_some_and(|p| (p.row, p.col) != (id, col))
                {
                    self.popup = None;
                    cx.notify();
                }
            }
            InputEvent::Blur => {
                if self
                    .popup
                    .as_ref()
                    .is_some_and(|p| (p.row, p.col) == (id, col))
                {
                    self.popup = None;
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } => {
                if self.popup.is_some() {
                    self.accept(None, window, cx);
                } else {
                    self.enter_next(id, col, window, cx);
                }
            }
        }
    }

    /// Enter: key → value of the same row, value → key of the next row.
    fn enter_next(&mut self, id: u64, col: Col, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.row_ix(id) else { return };
        match col {
            Col::Name => self.focus(id, Col::Value, window, cx),
            Col::Value => {
                self.ensure_trailing_row(window, cx);
                if let Some(next) = self.rows.get(ix + 1).map(|r| r.id) {
                    self.focus(next, Col::Name, window, cx);
                }
            }
        }
    }

    fn focus(&mut self, id: u64, col: Col, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.input(id, col).cloned() {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Recomputes the suggestions for the cell; `explicit` (Ctrl+Space) also
    /// lists everything for an empty query.
    fn update_popup(&mut self, id: u64, col: Col, explicit: bool, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter().find(|r| r.id == id) else {
            return;
        };
        let input = match col {
            Col::Name => &row.name,
            Col::Value => &row.value,
        };
        let state = input.read(cx);
        let text = state.value().to_string();
        let cursor = state.cursor().min(text.len());
        let cursor = if text.is_char_boundary(cursor) {
            cursor
        } else {
            text.len()
        };

        let mut result: Option<(Vec<Suggestion>, Replace)> = None;
        if col == Col::Value
            && !row.file
            && let Some((start, partial)) = kv_suggest::open_variable(&text[..cursor])
            && let Some(vars) = &self.vars
        {
            let vars = vars(cx);
            let items = kv_suggest::variables(
                vars.iter().map(|(n, v)| (n, v.value.as_str(), v.secret)),
                partial,
            );
            result = Some((items, Replace::Variable { start, end: cursor }));
        }
        if result.is_none() && self.kind == KvKind::Header {
            let items = match col {
                Col::Name => kv_suggest::header_names(&text, explicit),
                Col::Value => {
                    let header = row.name.read(cx).value().to_string();
                    kv_suggest::values_for_header(&header, &text, explicit)
                }
            };
            result = Some((items, Replace::Whole));
        }
        let new = result
            .filter(|(items, _)| !items.is_empty())
            .map(|(items, replace)| Popup {
                row: id,
                col,
                items,
                selected: 0,
                replace,
            });
        if new.is_some() || self.popup.is_some() {
            self.popup = new;
            cx.notify();
        }
    }

    /// Applies the selected suggestion (or `ix`).
    fn accept(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.take() else {
            return;
        };
        let Some(item) = popup.items.get(ix.unwrap_or(popup.selected)).cloned() else {
            return;
        };
        let Some(input) = self.input(popup.row, popup.col).cloned() else {
            return;
        };
        let text = input.read(cx).value().to_string();
        let new = match popup.replace {
            Replace::Whole => item.insert.clone(),
            Replace::Variable { start, end } => {
                let rest = text.get(end..).unwrap_or("");
                let rest = rest.strip_prefix("}}").unwrap_or(rest);
                format!("{}{{{{{}}}}}{rest}", &text[..start], item.insert)
            }
        };
        input.update(cx, |s, cx| s.set_value(new, window, cx));
        self.ensure_trailing_row(window, cx);
        self.edited(cx);
        if popup.col == Col::Name {
            // Header picked: offer its typical values right away.
            self.focus(popup.row, Col::Value, window, cx);
            self.update_popup(popup.row, Col::Value, true, cx);
        } else {
            self.focus(popup.row, Col::Value, window, cx);
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.popup.as_mut() else {
            return false;
        };
        let n = p.items.len() as isize;
        p.selected = ((p.selected as isize + delta).rem_euclid(n)) as usize;
        cx.notify();
        true
    }

    /// Up/Down without suggestions: same column in the previous/next row.
    fn move_row(
        &mut self,
        id: u64,
        col: Col,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ix) = self.row_ix(id) else {
            return false;
        };
        let target = ix as isize + delta;
        if target < 0 || target as usize >= self.rows.len() {
            return false;
        }
        let target = self.rows[target as usize].id;
        self.focus(target, col, window, cx);
        true
    }

    /// Pasting several lines into a cell splits them into rows.
    fn paste_lines(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            return false;
        };
        if text.lines().filter(|l| !l.trim().is_empty()).count() < 2 {
            return false;
        }
        let Ok(entries) = parse_entries(self.kind, &text) else {
            return false;
        };
        if entries.is_empty() {
            return false;
        }
        let Some(mut ix) = self.row_ix(id) else {
            return false;
        };
        if row_is_blank(&self.rows[ix], cx) {
            self.rows.remove(ix);
        } else {
            ix += 1;
        }
        let mut last = None;
        for (offset, e) in entries.iter().enumerate() {
            let row = self.new_row(e, window, cx);
            last = Some(row.id);
            self.rows.insert(ix + offset, row);
        }
        self.popup = None;
        self.ensure_trailing_row(window, cx);
        if let Some(last) = last {
            self.focus(last, Col::Value, window, cx);
        }
        self.edited(cx);
        true
    }

    fn remove_row(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.row_ix(id) {
            self.rows.remove(ix);
            if self.popup.as_ref().is_some_and(|p| p.row == id) {
                self.popup = None;
            }
            self.ensure_trailing_row(window, cx);
            self.edited(cx);
        }
    }

    fn set_file(&mut self, id: u64, file: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.row_ix(id) else { return };
        let row = &mut self.rows[ix];
        row.file = file;
        row.value.update(cx, |s, cx| {
            s.set_placeholder(value_placeholder(file), window, cx)
        });
        self.edited(cx);
    }

    fn choose_file(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.first()
            {
                let p = p.display().to_string();
                this.update_in(cx, |this, window, cx| {
                    if let Some(input) = this.input(id, Col::Value).cloned() {
                        input.update(cx, |s, cx| s.set_value(p, window, cx));
                        this.ensure_trailing_row(window, cx);
                        this.edited(cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn toggle_bulk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        if self.bulk {
            let text = self.bulk_editor.read(cx).value().to_string();
            match parse_entries(self.kind, &text) {
                Ok(entries) => {
                    self.bulk = false;
                    self.load(&entries, window, cx);
                }
                Err(e) => {
                    self.bulk_error = Some(e);
                    cx.notify();
                }
            }
        } else {
            match self.entries(cx) {
                Ok(entries) => {
                    let text = format_entries(self.kind, &entries);
                    self.bulk_editor
                        .update(cx, |e, cx| e.set_value(text, window, cx));
                    self.bulk = true;
                    self.bulk_error = None;
                    self.bulk_editor.update(cx, |e, cx| e.focus(window, cx));
                    cx.notify();
                }
                Err(e) => {
                    self.bulk_error = Some(e);
                    cx.notify();
                }
            }
        }
    }

    fn render_popup(&self, popup: &Popup, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let list = v_flex()
            .id("kv-suggest")
            .min_w(px(220.))
            .max_w(px(460.))
            .py_1()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .shadow_md()
            .children(popup.items.iter().enumerate().map(|(ix, item)| {
                let selected = ix == popup.selected;
                h_flex()
                    .id(("kv-suggestion", ix))
                    .h(px(24.))
                    .px_2()
                    .gap_4()
                    .text_xs()
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(theme.accent).text_color(theme.accent_foreground)
                    })
                    .when(!selected, |el| el.hover(|s| s.bg(theme.secondary)))
                    .child(
                        div()
                            .font_family(mono.clone())
                            .whitespace_nowrap()
                            .child(item.insert.clone()),
                    )
                    .when_some(item.detail.clone(), |el, d| {
                        el.child(
                            div()
                                .ml_auto()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(d),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.accept(Some(ix), window, cx);
                        }),
                    )
            }));
        div().absolute().left_0().top(px(ROW_H - 1.)).child(
            deferred(anchored().snap_to_window_with_margin(px(8.)).child(list)).with_priority(1),
        )
    }

    fn render_cell(&self, row: &Row, col: Col, invalid: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let danger = theme.danger;
        let id = row.id;
        let input = match col {
            Col::Name => &row.name,
            Col::Value => &row.value,
        };
        let popup = self.popup.as_ref().filter(|p| p.row == id && p.col == col);
        div()
            .relative()
            .h_full()
            .min_w_0()
            .flex()
            .items_center()
            .px_1()
            .key_context(CELL_CONTEXT)
            .when(!row.enabled, |el| el.opacity(0.5))
            .on_action(cx.listener(move |this, _: &SuggestUp, window, cx| {
                if !this.move_selection(-1, cx) && !this.move_row(id, col, -1, window, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(move |this, _: &SuggestDown, window, cx| {
                if !this.move_selection(1, cx) && !this.move_row(id, col, 1, window, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(move |this, _: &Dismiss, _, cx| {
                if this.popup.take().is_some() {
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(move |this, _: &Complete, _, cx| {
                this.update_popup(id, col, true, cx);
            }))
            .capture_action(cx.listener(move |this, _: &Paste, window, cx| {
                if this.paste_lines(id, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                Input::new(input)
                    .xsmall()
                    .appearance(false)
                    .font_family(theme.mono_font_family.clone()),
            )
            .when(invalid, |el| {
                // Underline the name: not a valid header token.
                el.child(
                    div()
                        .absolute()
                        .left_1()
                        .right_1()
                        .bottom(px(3.))
                        .h(px(2.))
                        .rounded_sm()
                        .bg(danger),
                )
            })
            .when_some(popup, |el, p| el.child(self.render_popup(p, cx)))
    }

    fn render_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let multipart = self.kind == KvKind::Multipart;
        let divider = theme.border.opacity(0.6);
        let check_w = px(32.);
        let actions_w = px(if multipart { 104. } else { 32. });
        let head = h_flex()
            .h(px(HEAD_H))
            .flex_none()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().w(check_w).flex_none())
            .child(div().w(relative(0.35)).flex_none().px_2().child("Key"))
            .child(div().flex_1().px_2().child("Value"))
            .child(div().w(actions_w).flex_none());
        let last = self.rows.len().saturating_sub(1);
        let rows =
            self.rows.iter().enumerate().map(|(ix, row)| {
                let id = row.id;
                let trailing = ix == last && row_is_blank(row, cx);
                let group: SharedString = format!("kv-row-{id}").into();
                let invalid = self.kind == KvKind::Header && {
                    let n = row.name.read(cx).value();
                    !n.trim().is_empty() && !is_token(n.trim())
                };
                h_flex()
                    .id(("kv-row", id))
                    .group(group.clone())
                    .h(px(ROW_H))
                    .flex_none()
                    .border_b_1()
                    .border_color(divider)
                    .hover(|s| s.bg(theme.secondary.opacity(0.5)))
                    .child(div().w(check_w).flex_none().flex().justify_center().when(
                        !trailing,
                        |el| {
                            el.child(
                                Checkbox::new(("kv-enabled", id))
                                    .checked(row.enabled)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(ix) = this.row_ix(id) {
                                            this.rows[ix].enabled = *checked;
                                            this.edited(cx);
                                        }
                                    })),
                            )
                        },
                    ))
                    .child(
                        self.render_cell(row, Col::Name, invalid, cx)
                            .w(relative(0.35))
                            .flex_none()
                            .border_r_1()
                            .border_color(divider),
                    )
                    .child(self.render_cell(row, Col::Value, false, cx).flex_1())
                    .child(
                        h_flex()
                            .w(actions_w)
                            .flex_none()
                            .justify_end()
                            .pr_1()
                            .gap_0p5()
                            .when(multipart && !trailing, |el| {
                                el.child(
                                    Button::new(("kv-kind", id))
                                        .xsmall()
                                        .ghost()
                                        .label(if row.file { "File" } else { "Text" })
                                        .tooltip("Send this field as text or as a file")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let file = this
                                                .row_ix(id)
                                                .map(|ix| !this.rows[ix].file)
                                                .unwrap_or(false);
                                            this.set_file(id, file, window, cx);
                                        })),
                                )
                                .when(row.file, |el| {
                                    el.child(
                                        Button::new(("kv-browse", id))
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::File)
                                            .tooltip("Choose file…")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.choose_file(id, window, cx)
                                            })),
                                    )
                                })
                            })
                            .when(!trailing, |el| {
                                el.child(
                                    div()
                                        .opacity(0.)
                                        .group_hover(group.clone(), |s| s.opacity(1.))
                                        .child(
                                            Button::new(("kv-remove", id))
                                                .xsmall()
                                                .ghost()
                                                .icon(IconName::Close)
                                                .tooltip("Remove")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.remove_row(id, window, cx)
                                                    },
                                                )),
                                        ),
                                )
                            }),
                    )
            });
        v_flex()
            .id("kv-table")
            .size_full()
            .overflow_y_scroll()
            .child(head)
            .children(rows)
            .into_any_element()
    }
}

impl Render for KvTable {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body = if self.bulk {
            div()
                .flex_1()
                .min_h_0()
                .child(Editor::new(&self.bulk_editor).h_full())
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(self.render_table(cx))
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(28.))
                    .px_3()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(if self.bulk {
                                self.kind.bulk_hint()
                            } else {
                                self.hint
                            }),
                    )
                    .child(
                        Button::new("kv-bulk")
                            .xsmall()
                            .ghost()
                            .label(if self.bulk { "Table" } else { "Bulk Edit" })
                            .tooltip(if self.bulk {
                                "Back to the table"
                            } else {
                                "Edit all entries as text"
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_bulk(window, cx)),
                            ),
                    ),
            )
            .when_some(self.bulk_error.clone(), |el, e| {
                el.child(
                    div()
                        .flex_none()
                        .px_3()
                        .pb_1()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(e),
                )
            })
            .child(body)
    }
}

fn value_placeholder(file: bool) -> &'static str {
    if file {
        "Path to file or {{variable}}"
    } else {
        "Value"
    }
}

fn row_is_blank(row: &Row, cx: &App) -> bool {
    row.name.read(cx).value().is_empty() && row.value.read(cx).value().is_empty()
}

/// RFC 9110 token characters, as accepted for header names.
fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Entries as bulk text in the format of `kind`.
pub fn format_entries(kind: KvKind, entries: &[Entry]) -> String {
    let sep = if kind == KvKind::Header { ": " } else { "=" };
    let mut out = String::new();
    for e in entries {
        if !e.enabled {
            out.push_str("# ");
        }
        out.push_str(&e.name);
        out.push_str(sep);
        if kind == KvKind::Multipart && e.file {
            out.push('@');
        } else if kind == KvKind::Multipart && e.value.starts_with('@') {
            out.push('\\');
        }
        out.push_str(&e.value);
        out.push('\n');
    }
    out
}

/// Parses bulk text in the format of `kind`.
pub fn parse_entries(kind: KvKind, text: &str) -> Result<Vec<Entry>, String> {
    let entries = match kind {
        KvKind::Header => oxide_core::model::parse_header_lines(text)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|kv| Entry {
                name: kv.name,
                value: kv.value,
                enabled: kv.enabled,
                file: false,
            })
            .collect(),
        KvKind::Query => parse_kv_lines(text, "Parameter")?,
        KvKind::Form => parse_kv_lines(text, "Form")?,
        KvKind::Multipart => parse_kv_lines(text, "Multipart")?
            .into_iter()
            .map(|mut e| {
                if let Some(path) = e.value.strip_prefix('@') {
                    e.value = path.trim().to_string();
                    e.file = true;
                } else if let Some(rest) = e.value.strip_prefix("\\@") {
                    e.value = format!("@{rest}");
                }
                e
            })
            .collect(),
    };
    Ok(entries)
}

/// `name=value` lines; empty lines are skipped, `#` lines are disabled entries.
fn parse_kv_lines(text: &str, what: &str) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    for (ix, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (enabled, rest) = match trimmed.strip_prefix('#') {
            Some(rest) => (false, rest.trim_start()),
            None => (true, trimmed),
        };
        let Some((n, v)) = rest.split_once('=') else {
            if !enabled {
                continue; // a plain comment
            }
            return Err(format!("{what} line {}: expected name=value", ix + 1));
        };
        out.push(Entry {
            name: n.trim().to_string(),
            value: v.trim().to_string(),
            enabled,
            file: false,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    // The Kit glob re-exports GPUI's `test` attribute; use the standard one.
    use core::prelude::v1::test;

    fn e(name: &str, value: &str) -> Entry {
        Entry {
            name: name.into(),
            value: value.into(),
            enabled: true,
            file: false,
        }
    }

    #[test]
    fn multipart_round_trip() {
        let mut file = e("image", "/tmp/a b.png");
        file.file = true;
        let entries = vec![e("note", "hi"), file, e("at", "@home")];
        let text = format_entries(KvKind::Multipart, &entries);
        assert_eq!(text, "note=hi\nimage=@/tmp/a b.png\nat=\\@home\n");
        assert_eq!(parse_entries(KvKind::Multipart, &text).unwrap(), entries);
    }

    #[test]
    fn kv_round_trip() {
        let kv = parse_entries(
            KvKind::Form,
            "a=1\n\n b = two words \n# off=x\n# just a comment\nc=",
        )
        .unwrap();
        let mut off = e("off", "x");
        off.enabled = false;
        assert_eq!(kv, vec![e("a", "1"), e("b", "two words"), off, e("c", "")]);
        let text = format_entries(KvKind::Form, &kv);
        assert_eq!(parse_entries(KvKind::Form, &text).unwrap(), kv);
        assert!(parse_entries(KvKind::Query, "novalue").is_err());
    }

    #[test]
    fn header_round_trip() {
        let mut off = e("X-Off", "1");
        off.enabled = false;
        let entries = vec![e("Accept", "application/json"), off];
        let text = format_entries(KvKind::Header, &entries);
        assert_eq!(text, "Accept: application/json\n# X-Off: 1\n");
        assert_eq!(parse_entries(KvKind::Header, &text).unwrap(), entries);
        assert!(parse_entries(KvKind::Header, "Bad Name: x").is_err());
    }

    #[test]
    fn header_tokens() {
        assert!(is_token("X-Request-ID"));
        assert!(!is_token("Bad Name"));
        assert!(!is_token("a:b"));
        assert!(!is_token(""));
    }
}
