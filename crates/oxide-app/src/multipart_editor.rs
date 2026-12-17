//! Edits multipart rows without converting filenames and text into a line protocol.

use std::path::PathBuf;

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
use oxide_core::FormField;

pub struct MultipartEdited;
impl EventEmitter<MultipartEdited> for MultipartEditor {}

struct Row {
    enabled: bool,
    file: bool,
    name: Entity<InputState>,
    value: Entity<InputState>,
    content_type: Entity<InputState>,
    show_content_type: bool,
    _subscriptions: [Subscription; 3],
}

#[derive(Default)]
pub struct MultipartEditor {
    rows: Vec<Row>,
    message: Option<String>,
    revision: usize,
}

impl MultipartEditor {
    pub fn load(&mut self, parts: &[FormField], window: &mut Window, cx: &mut Context<Self>) {
        self.revision += 1;
        self.rows.clear();
        self.message = None;
        for part in parts {
            self.add(part.clone(), window, cx);
        }
        cx.notify();
    }

    fn add(&mut self, part: FormField, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Field name")
                .default_value(part.name)
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Text or local file path")
                .default_value(part.value)
        });
        let show_content_type = !part.content_type.is_empty();
        let content_type = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("e.g. application/json")
                .default_value(part.content_type)
        });
        let subscriptions = [&name, &value, &content_type].map(|input| {
            cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.changed(cx);
                }
            })
        });
        self.rows.push(Row {
            enabled: part.enabled,
            file: part.file,
            name,
            value,
            content_type,
            show_content_type,
            _subscriptions: subscriptions,
        });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.message = None;
        cx.emit(MultipartEdited);
        cx.notify();
    }

    pub fn fields(&self, cx: &App) -> Result<Vec<FormField>, String> {
        let mut parts = Vec::new();
        for row in &self.rows {
            let name = row.name.read(cx).value().trim().to_owned();
            let value = row.value.read(cx).value().to_string();
            if name.is_empty() && value.is_empty() && !row.file {
                continue;
            }
            if row.enabled && name.is_empty() {
                return Err("Give every enabled multipart row a field name.".into());
            }
            parts.push(FormField {
                name,
                value,
                enabled: row.enabled,
                file: row.file,
                content_type: row.content_type.read(cx).value().trim().to_owned(),
            });
        }
        Ok(parts)
    }

    pub fn choose_files(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick(None, window, cx);
    }

    fn pick(
        &self,
        target: Option<Entity<InputState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = self.revision;
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: target.is_none(),
            prompt: Some("Choose request files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = selection.await;
            this.update_in(cx, |this, window, cx| {
                if this.revision != revision {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => this.apply_paths(paths, target, window, cx),
                    Ok(Err(_)) => {
                        this.message = Some(
                            "The file picker is unavailable. Enter a local path in a File row."
                                .into(),
                        );
                        cx.notify();
                    }
                    _ => {}
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply_paths(
        &mut self,
        paths: Vec<PathBuf>,
        target: Option<Entity<InputState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut paths = paths
            .into_iter()
            .map(|path| path.into_os_string().into_string())
            .peekable();
        if paths.peek().is_none() {
            return;
        }
        let mut skipped = false;
        if let Some(target) = target {
            if !self.rows.iter().any(|row| row.value == target && row.file) {
                return;
            }
            match paths.next() {
                Some(Ok(path)) => target.update(cx, |input, cx| input.set_value(path, window, cx)),
                _ => skipped = true,
            }
        } else {
            for path in paths {
                match path {
                    Ok(path) => self.add(FormField::file("file", path), window, cx),
                    Err(_) => skipped = true,
                }
            }
        }
        self.changed(cx);
        if skipped {
            self.message = Some("A selected file path could not be represented as text.".into());
            cx.notify();
        }
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        match crate::request_panel::parse_form_lines(&text) {
            Ok(parts) if !parts.is_empty() => {
                for part in parts {
                    self.add(part, window, cx);
                }
                self.changed(cx);
            }
            Ok(_) => self.message = Some("The clipboard has no multipart fields.".into()),
            Err(error) => self.message = Some(error),
        }
        cx.notify();
    }
}

impl Render for MultipartEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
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
                            .child("Multipart fields"),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                Button::new("multipart-paste")
                                    .ghost()
                                    .small()
                                    .label("Paste fields")
                                    .tooltip("Paste name=value or name=@path lines")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.paste(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("multipart-add-field")
                                    .small()
                                    .label("Add field")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add(FormField::text("", ""), window, cx);
                                        if let Some(row) = this.rows.last() {
                                            row.name
                                                .update(cx, |input, cx| input.focus(window, cx));
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("multipart-add-files")
                                    .primary()
                                    .small()
                                    .label("Add files…")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_files(window, cx)
                                    })),
                            ),
                    ),
            )
            .when_some(self.message.clone(), |element, message| {
                element.child(div().text_xs().text_color(theme.warning).child(message))
            })
            .child(
                v_flex()
                    .id("multipart-rows")
                    .gap_2()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(self.rows.is_empty(), |element| {
                        element.child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Add text fields or choose one or more files."),
                        )
                    })
                    .children(self.rows.iter().enumerate().map(|(index, row)| {
                        let value = row.value.clone();
                        let has_path = !value.read(cx).value().trim().is_empty();
                        let filename = value
                            .read(cx)
                            .value()
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or("")
                            .to_owned();
                        let name_empty = row.name.read(cx).value().trim().is_empty();
                        v_flex()
                            .p_2()
                            .gap_2()
                            .border_1()
                            .border_color(theme.border)
                            .rounded(crate::style::CONTROL_RADIUS)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Checkbox::new(("multipart-enabled", index))
                                            .checked(row.enabled)
                                            .label(format!("{}", index + 1))
                                            .on_click(cx.listener(
                                                move |this, enabled: &bool, _, cx| {
                                                    this.rows[index].enabled = *enabled;
                                                    this.changed(cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&row.name)
                                                .small()
                                                .aria_label("Multipart field name"),
                                        ),
                                    )
                                    .child(
                                        Button::new(("multipart-kind", index))
                                            .small()
                                            .label(if row.file { "File" } else { "Text" })
                                            .tooltip("Switch between Text and File")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.rows[index].file = !this.rows[index].file;
                                                this.changed(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("multipart-content-type", index))
                                            .ghost()
                                            .small()
                                            .label("Content-Type")
                                            .tooltip("Set the Content-Type of this part")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let row = &mut this.rows[index];
                                                row.show_content_type = !row.show_content_type;
                                                if row.show_content_type {
                                                    row.content_type.update(cx, |input, cx| {
                                                        input.focus(window, cx)
                                                    });
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("multipart-remove", index))
                                            .ghost()
                                            .small()
                                            .icon(IconName::Close)
                                            .accessibility_label("Remove multipart row")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.rows.remove(index);
                                                this.changed(cx);
                                            })),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(
                                        Input::new(&row.value).small().aria_label(if row.file {
                                            "Local file path"
                                        } else {
                                            "Multipart text value"
                                        }),
                                    ))
                                    .when(row.file, |element| {
                                        element.child(
                                            Button::new(("multipart-browse", index))
                                                .small()
                                                .label("Choose…")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.pick(Some(value.clone()), window, cx)
                                                    },
                                                )),
                                        )
                                    }),
                            )
                            .when(
                                row.show_content_type
                                    || !row.content_type.read(cx).value().is_empty(),
                                |element| {
                                    element.child(
                                        Input::new(&row.content_type)
                                            .small()
                                            .aria_label("Part Content-Type"),
                                    )
                                },
                            )
                            .when(row.file && has_path, |element| {
                                element.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(format!("File · {filename}")),
                                )
                            })
                            .when(
                                row.enabled && (row.file && !has_path || name_empty && has_path),
                                |element| {
                                    element.child(div().text_xs().text_color(theme.warning).child(
                                        if name_empty {
                                            "Field name required"
                                        } else {
                                            "Choose a file or enter its path"
                                        },
                                    ))
                                },
                            )
                    })),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(
                "Use the field name your API expects. Files are read when you send the request.",
            ))
    }
}
