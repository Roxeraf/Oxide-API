//! Editable key/value rows shared by the request header and query panels.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{KeyValue, model::parse_header_lines};

pub struct TableEdited;
impl EventEmitter<TableEdited> for KvTable {}

struct Row {
    enabled: bool,
    name: Entity<InputState>,
    value: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

pub struct KvTable {
    headers: bool,
    rows: Vec<Row>,
    paste_error: Option<String>,
}

impl KvTable {
    pub fn new(headers: bool) -> Self {
        Self {
            headers,
            rows: Vec::new(),
            paste_error: None,
        }
    }

    fn append(&mut self, value: KeyValue, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(value.name));
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value.value));
        let subscriptions = [&name, &input].map(|field| {
            cx.subscribe(field, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.emit(TableEdited);
                    cx.notify();
                }
            })
        });
        self.rows.push(Row {
            enabled: value.enabled,
            name,
            value: input,
            _subscriptions: subscriptions,
        });
    }

    pub fn load(&mut self, entries: &[KeyValue], window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        self.paste_error = None;
        for entry in entries {
            self.append(entry.clone(), window, cx);
        }
        cx.notify();
    }

    pub fn entries(&self, cx: &App) -> Result<Vec<KeyValue>, String> {
        let mut entries = Vec::new();
        for (index, row) in self.rows.iter().enumerate() {
            let name = row.name.read(cx).value().trim().to_owned();
            let value = row.value.read(cx).value().to_string();
            if name.is_empty() && value.is_empty() {
                continue;
            }
            if row.enabled && (name.is_empty() || self.invalid_header(&name)) {
                return Err(format!(
                    "{} row {} has an invalid name.",
                    if self.headers { "Header" } else { "Query" },
                    index + 1
                ));
            }
            entries.push(KeyValue {
                name,
                value,
                enabled: row.enabled,
            });
        }
        Ok(entries)
    }

    fn invalid_header(&self, name: &str) -> bool {
        if !self.headers {
            return false;
        }
        let invalid = |literal: &str| {
            literal
                .bytes()
                .any(|ch| !ch.is_ascii_alphanumeric() && !b"!#$%&'*+-.^_`|~".contains(&ch))
        };
        let mut start = 0;
        for (begin, end, _) in oxide_core::vars::references(name) {
            if invalid(&name[start..begin]) {
                return true;
            }
            start = end;
        }
        invalid(&name[start..])
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        let parsed = if text.contains('\t') {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| {
                    let (name, value) = line.split_once('\t').ok_or("Expected two columns")?;
                    Ok(KeyValue::new(name.trim(), value.trim()))
                })
                .collect::<Result<Vec<_>, &str>>()
                .map_err(str::to_string)
        } else if self.headers {
            parse_header_lines(&text).map_err(|error| error.to_string())
        } else {
            crate::request_panel::parse_kv_lines(&text, "Parameter")
        };
        match parsed {
            Ok(rows) if !rows.is_empty() => {
                self.paste_error = None;
                for row in rows {
                    self.append(row, window, cx);
                }
                cx.emit(TableEdited);
            }
            Ok(_) => self.paste_error = Some("The clipboard has no rows.".into()),
            Err(error) => self.paste_error = Some(error),
        }
        cx.notify();
    }
}

impl Render for KvTable {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let title = if self.headers {
            "Headers"
        } else {
            "Query parameters"
        };
        v_flex()
            .size_full()
            .min_h_0()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("paste-kv")
                                    .ghost()
                                    .small()
                                    .label("Paste rows")
                                    .tooltip("Paste two columns or raw text")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.paste(window, cx)),
                                    ),
                            )
                            .child(Button::new("add-kv").small().label("Add row").on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.append(KeyValue::new("", ""), window, cx);
                                    if let Some(row) = this.rows.last() {
                                        row.name.update(cx, |input, cx| input.focus(window, cx));
                                    }
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .when_some(self.paste_error.clone(), |element, error| {
                element.child(div().text_xs().text_color(theme.danger).child(error))
            })
            .child(
                v_flex()
                    .id("kv-rows")
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(self.rows.is_empty(), |element| {
                        element.child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Add a row or paste a list from the clipboard."),
                        )
                    })
                    .children(self.rows.iter().enumerate().map(|(index, row)| {
                        let name = row.name.read(cx).value();
                        let bad_name = row.enabled
                            && (self.invalid_header(name.trim())
                                || (name.trim().is_empty()
                                    && !row.value.read(cx).value().is_empty()));
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Checkbox::new(("kv-enabled", index))
                                            .checked(row.enabled)
                                            .label(format!("Row {}", index + 1))
                                            .on_click(cx.listener(
                                                move |this, value: &bool, _, cx| {
                                                    this.rows[index].enabled = *value;
                                                    cx.emit(TableEdited);
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&row.name).small().aria_label("Name"),
                                        ),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&row.value).small().aria_label("Value"),
                                        ),
                                    )
                                    .child(
                                        Button::new(("remove-kv", index))
                                            .ghost()
                                            .small()
                                            .icon(IconName::Close)
                                            .accessibility_label("Remove row")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.rows.remove(index);
                                                cx.emit(TableEdited);
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .when(bad_name, |element| {
                                element.child(
                                    div()
                                        .pl_3()
                                        .text_xs()
                                        .text_color(theme.danger)
                                        .child("Enter a valid name."),
                                )
                            })
                    })),
            )
    }
}
