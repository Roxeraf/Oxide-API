//! Request editor: query parameters, headers, body, auth, settings,
//! documentation and saved examples. The method and URL live in the tab's
//! request bar.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    text::TextView,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::Example;
use oxide_core::{Auth, Body, FormField, KeyValue, RequestSettings, RequestSpec};

use crate::Services;
use crate::auth_editor::{AuthEdited, AuthEditor, VarsFn};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Params,
    Headers,
    Body,
    Auth,
    Settings,
    Docs,
    Examples,
}

/// Emitted whenever the user changes anything in the panel.
pub struct Edited;

/// The user picked a saved example to look at (index into the examples).
pub struct ShowExample(pub usize);

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    None,
    Json,
    Xml,
    Text,
    Form,
    Multipart,
    Binary,
}

impl BodyMode {
    const ALL: [BodyMode; 7] = [
        BodyMode::None,
        BodyMode::Json,
        BodyMode::Xml,
        BodyMode::Text,
        BodyMode::Form,
        BodyMode::Multipart,
        BodyMode::Binary,
    ];
    fn label(self) -> &'static str {
        match self {
            BodyMode::None => "None",
            BodyMode::Json => "JSON",
            BodyMode::Xml => "XML",
            BodyMode::Text => "Text",
            BodyMode::Form => "Form URL-encoded",
            BodyMode::Multipart => "Multipart",
            BodyMode::Binary => "File",
        }
    }
    fn language(self) -> &'static str {
        match self {
            BodyMode::Json => "json",
            BodyMode::Xml => "html",
            _ => "plaintext",
        }
    }
}

/// One `:name` from the URL with its value input.
struct PathVar {
    name: SharedString,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct RequestPanel {
    section: Section,
    /// In URL order; rebuilt when the set of `:name`s in the URL changes.
    path_vars: Vec<PathVar>,
    /// Values of path variables no longer in the URL, restored if the name
    /// comes back while editing (not saved).
    path_stash: HashMap<String, String>,
    params: Entity<EditorState>,
    headers: Entity<EditorState>,
    body_mode: BodyMode,
    body: Entity<EditorState>,
    /// Path of the file sent as the body in `Binary` mode.
    body_file: Entity<InputState>,
    auth: Entity<AuthEditor>,
    description: Entity<EditorState>,
    /// Docs are shown rendered; the editor appears on "Edit".
    editing_docs: bool,
    examples: Vec<Example>,
    timeout_ms: Entity<InputState>,
    follow_redirects: bool,
    verify_tls: bool,
    /// Settings without an editor here (max redirects, body limit) are kept as loaded.
    base_settings: RequestSettings,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Edited> for RequestPanel {}
impl EventEmitter<ShowExample> for RequestPanel {}

/// The parts of a request this panel owns.
pub struct RequestParts {
    pub description: String,
    pub path_vars: Vec<KeyValue>,
    pub query: Vec<KeyValue>,
    pub headers: Vec<KeyValue>,
    pub body: Body,
    pub auth: Auth,
    pub settings: RequestSettings,
}

impl RequestPanel {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let headers = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .placeholder(
                    "Accept: application/json\n# X-Disabled: lines starting with # are skipped",
                )
        });
        let params = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .placeholder("page=1\n# limit=50  (lines starting with # are skipped)")
        });
        let body = cx.new(|cx| EditorState::new(window, cx).language("json"));
        let description = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("plaintext")
                .placeholder("Documentation for this request (Markdown)")
        });
        let body_file = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Path to the file to send, or {{variable}}")
        });
        let auth = cx.new(|cx| AuthEditor::new(services, true, window, cx));
        let timeout_ms = cx.new(|cx| InputState::new(window, cx).default_value("30000"));

        let mut subscriptions = vec![cx.subscribe(&auth, |this, _, _: &AuthEdited, cx| {
            this.changed(cx);
        })];
        for e in [&params, &headers, &body, &description] {
            subscriptions.push(cx.subscribe(e, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(Edited);
                }
            }));
        }
        for e in [&body_file, &timeout_ms] {
            subscriptions.push(cx.subscribe(e, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(Edited);
                }
            }));
        }

        Self {
            section: Section::Params,
            path_vars: Vec::new(),
            path_stash: HashMap::new(),
            params,
            headers,
            body_mode: BodyMode::None,
            body,
            body_file,
            auth,
            description,
            editing_docs: false,
            examples: Vec::new(),
            timeout_ms,
            follow_redirects: true,
            verify_tls: true,
            base_settings: RequestSettings::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_vars(&mut self, vars: VarsFn, cx: &mut Context<Self>) {
        self.auth.update(cx, |a, _| a.set_vars(vars));
    }

    /// What `Inherit` auth resolves to, shown in the Auth section.
    pub fn set_inherit_hint(&mut self, hint: Option<String>, cx: &mut Context<Self>) {
        self.auth.update(cx, |a, cx| a.set_inherit_hint(hint, cx));
    }

    pub fn set_examples(&mut self, examples: Vec<Example>, cx: &mut Context<Self>) {
        self.examples = examples;
        if self.section == Section::Examples && self.examples.is_empty() {
            self.section = Section::Params;
        }
        cx.notify();
    }

    /// Replaces every field with the request's values (no `Edited` event).
    pub fn load(&mut self, spec: &RequestSpec, window: &mut Window, cx: &mut Context<Self>) {
        let set = |e: &Entity<InputState>, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            e.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
        };
        let set_editor =
            |e: &Entity<EditorState>, v: String, window: &mut Window, cx: &mut Context<Self>| {
                e.update(cx, |s, cx| s.set_value(v, window, cx));
            };
        set_editor(&self.params, kv_lines(&spec.query, "="), window, cx);
        self.path_vars.clear();
        self.path_stash = spec
            .path_vars
            .iter()
            .map(|kv| (kv.name.clone(), kv.value.clone()))
            .collect();
        self.sync_path_vars(&spec.url, window, cx);
        set_editor(&self.headers, kv_lines(&spec.headers, ": "), window, cx);
        let (mode, text) = match &spec.body {
            Body::None => (BodyMode::None, String::new()),
            Body::Json(t) => (BodyMode::Json, t.clone()),
            Body::Xml(t) => (BodyMode::Xml, t.clone()),
            Body::Text(t) => (BodyMode::Text, t.clone()),
            Body::FormUrlEncoded(kv) => (BodyMode::Form, kv_lines(kv, "=")),
            Body::Multipart(fields) => (BodyMode::Multipart, form_lines(fields)),
            Body::Binary(_) => (BodyMode::Binary, String::new()),
        };
        let file = match &spec.body {
            Body::Binary(path) => path.clone(),
            _ => String::new(),
        };
        self.body_file
            .update(cx, |s, cx| s.set_value(file, window, cx));
        let description = spec.description.clone();
        self.editing_docs = description.is_empty();
        self.description
            .update(cx, |e, cx| e.set_value(description, window, cx));
        self.body_mode = mode;
        self.body.update(cx, |e, cx| {
            e.set_highlighter(mode.language(), cx);
            e.set_value(text, window, cx);
        });
        self.auth.update(cx, |a, cx| a.load(&spec.auth, window, cx));
        set(
            &self.timeout_ms,
            &spec.settings.timeout.as_millis().to_string(),
            window,
            cx,
        );
        self.follow_redirects = spec.settings.follow_redirects;
        self.verify_tls = spec.settings.verify_tls;
        self.base_settings = spec.settings.clone();
        self.section = if !spec.query.is_empty() || !self.path_vars.is_empty() {
            Section::Params
        } else if mode != BodyMode::None {
            Section::Body
        } else if !spec.headers.is_empty() {
            Section::Headers
        } else if !matches!(spec.auth, Auth::None | Auth::Inherit) {
            Section::Auth
        } else {
            Section::Params
        };
        cx.notify();
    }

    /// Keeps one value input per `:name` in `url` (no `Edited` event: the URL
    /// change that caused this already marks the request as edited).
    pub fn sync_path_vars(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let names = oxide_core::resolve::path_variable_names(url);
        if names
            .iter()
            .map(String::as_str)
            .eq(self.path_vars.iter().map(|p| p.name.as_ref()))
        {
            return;
        }
        let mut old: Vec<PathVar> = std::mem::take(&mut self.path_vars);
        for name in names {
            if let Some(ix) = old.iter().position(|p| p.name.as_ref() == name) {
                self.path_vars.push(old.remove(ix));
                continue;
            }
            let value = self.path_stash.remove(&name).unwrap_or_default();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Value or {{variable}}")
                    .default_value(value)
            });
            let subscription = cx.subscribe(&input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(Edited);
                }
            });
            self.path_vars.push(PathVar {
                name: name.into(),
                input,
                _subscription: subscription,
            });
        }
        for gone in old {
            let value = gone.input.read(cx).value().to_string();
            self.path_stash.insert(gone.name.to_string(), value);
        }
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(Edited);
        cx.notify();
    }

    /// Collects the panel's fields, validating what can be validated locally.
    pub fn parts(&self, cx: &App) -> Result<RequestParts, String> {
        let query = parse_kv_lines(&self.params.read(cx).value(), "Parameter")?;
        let headers = oxide_core::model::parse_header_lines(&self.headers.read(cx).value())
            .map_err(|e| e.to_string())?;
        let text = self.body.read(cx).value().to_string();
        let body = match self.body_mode {
            BodyMode::None => Body::None,
            BodyMode::Json => Body::Json(text),
            BodyMode::Xml => Body::Xml(text),
            BodyMode::Text => Body::Text(text),
            BodyMode::Form => Body::FormUrlEncoded(parse_kv_lines(&text, "Form")?),
            BodyMode::Multipart => Body::Multipart(parse_form_lines(&text)?),
            BodyMode::Binary => Body::Binary(self.body_file.read(cx).value().trim().to_string()),
        };
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let auth = self.auth.read(cx).auth(cx);
        let timeout_ms: u64 = val(&self.timeout_ms)
            .trim()
            .parse()
            .ok()
            .filter(|v| *v > 0)
            .ok_or("Timeout must be a positive number of milliseconds")?;
        let settings = RequestSettings {
            timeout: Duration::from_millis(timeout_ms),
            follow_redirects: self.follow_redirects,
            verify_tls: self.verify_tls,
            ..self.base_settings.clone()
        };
        let path_vars = self
            .path_vars
            .iter()
            .map(|p| KeyValue::new(p.name.to_string(), p.input.read(cx).value().to_string()))
            .collect();
        Ok(RequestParts {
            description: self.description.read(cx).value().to_string(),
            path_vars,
            query,
            headers,
            body,
            auth,
            settings,
        })
    }

    fn set_body_mode(&mut self, mode: BodyMode, cx: &mut Context<Self>) {
        self.body_mode = mode;
        self.body
            .update(cx, |e, cx| e.set_highlighter(mode.language(), cx));
        self.changed(cx);
    }

    fn render_lines(editor: &Entity<EditorState>, hint: &'static str, cx: &App) -> AnyElement {
        v_flex()
            .size_full()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
            .child(div().flex_1().min_h_0().child(Editor::new(editor).h_full()))
            .into_any_element()
    }

    fn render_params(&self, cx: &mut Context<Self>) -> AnyElement {
        let lines = Self::render_lines(
            &self.params,
            "Query parameters, one per line: name=value. Appended to the URL's own query.",
            cx,
        );
        if self.path_vars.is_empty() {
            return lines;
        }
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .px_3()
                    .pt_1()
                    .pb_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().text_xs().text_color(muted).child(
                            "Path variables, filled into the URL's :name segments (encoded).",
                        ),
                    )
                    .children(self.path_vars.iter().map(|p| {
                        h_flex()
                            .gap_3()
                            .child(
                                div()
                                    .w(px(110.))
                                    .text_sm()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(format!(":{}", p.name)),
                            )
                            .child(div().w(px(360.)).child(Input::new(&p.input).small()))
                    })),
            )
            .child(div().flex_1().min_h_0().child(lines))
            .into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .child(
                h_flex().px_2().py_1().child(
                    TabBar::new("body-mode")
                        .segmented()
                        .xsmall()
                        .selected_index(
                            BodyMode::ALL
                                .iter()
                                .position(|m| *m == self.body_mode)
                                .unwrap_or(0),
                        )
                        .children(BodyMode::ALL.iter().map(|m| Tab::new().label(m.label())))
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.set_body_mode(BodyMode::ALL[*ix], cx);
                        })),
                ),
            )
            .child(match self.body_mode {
                BodyMode::None => div()
                    .p_3()
                    .text_sm()
                    .text_color(muted)
                    .child("This request has no body.")
                    .into_any_element(),
                BodyMode::Binary => v_flex()
                    .p_3()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.body_file).small()))
                            .child(
                                Button::new("body-file-browse")
                                    .small()
                                    .label("Choose…")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_file(window, cx)
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        "The file is read when the request is sent. Content-Type follows the file \
                         extension unless set in Headers.",
                    ))
                    .into_any_element(),
                BodyMode::Form | BodyMode::Multipart => v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().px_3().text_xs().text_color(muted).child(
                        if self.body_mode == BodyMode::Multipart {
                            "One field per line: name=value, or name=@/path/to/file for a file. \
                             Start a text value with \\@ to send a literal @."
                        } else {
                            "One field per line: name=value."
                        },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .child(Editor::new(&self.body).h_full()),
                    )
                    .into_any_element(),
                _ => div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.body).h_full())
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                    this.body_file
                        .update(cx, |s, cx| s.set_value(p, window, cx));
                    this.changed(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn render_docs(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let text = self.description.read(cx).value().to_string();
        let editing = self.editing_docs || text.trim().is_empty();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(if editing {
                        "Markdown. Saved with the request and exported as its Postman description."
                    } else {
                        "Documentation"
                    }))
                    .child(div().flex_1())
                    .when(!text.trim().is_empty(), |el| {
                        el.child(
                            Button::new("docs-toggle")
                                .xsmall()
                                .ghost()
                                .label(if editing { "Preview" } else { "Edit" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.editing_docs = !this.editing_docs;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(if editing {
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.description).h_full())
                    .into_any_element()
            } else {
                div()
                    .id("docs-view")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .pb_4()
                    .text_sm()
                    .child(TextView::markdown("request-docs", text).selectable(true))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_examples(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        v_flex()
            .id("examples")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_0p5()
            .child(div().px_1().pb_1().text_xs().text_color(theme.muted_foreground).child(
                "Saved responses (documentation). Click one to view it in the response panel; nothing is sent.",
            ))
            .children(self.examples.iter().enumerate().map(|(ix, e)| {
                let status = if e.status == 0 {
                    "—".to_string()
                } else {
                    format!("{} {}", e.status, e.status_text)
                };
                h_flex()
                    .id(("example", ix))
                    .px_2()
                    .py_1()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary))
                    .child(
                        div()
                            .w(px(140.))
                            .flex_none()
                            .text_sm()
                            .text_color(crate::style::status_color(e.status, cx))
                            .child(status),
                    )
                    .child(div().text_sm().child(e.name.clone()))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(ShowExample(ix))))
            }))
            .into_any_element()
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        v_flex()
            .p_3()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(div().w(px(110.)).text_sm().text_color(muted).child("Timeout (ms)"))
                    .child(div().w(px(140.)).child(Input::new(&self.timeout_ms).small())),
            )
            .child(
                Checkbox::new("follow-redirects")
                    .label(format!("Follow redirects (max {})", self.base_settings.max_redirects))
                    .checked(self.follow_redirects)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.follow_redirects = *checked;
                        this.changed(cx);
                    })),
            )
            .child(
                Checkbox::new("verify-tls")
                    .label("Verify TLS certificates")
                    .checked(self.verify_tls)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.verify_tls = *checked;
                        this.changed(cx);
                    })),
            )
            .when(!self.verify_tls, |el| {
                el.child(div().text_sm().text_color(danger).child(
                    "Warning: certificate and hostname verification is OFF for this request. \
                     Anyone on the network path could read or modify the traffic. Only use this for local test servers.",
                ))
            })
            .into_any_element()
    }
}

/// `name=value` lines; empty lines are skipped, `#` lines are disabled entries.
fn parse_kv_lines(text: &str, what: &str) -> Result<Vec<KeyValue>, String> {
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
        let mut kv = KeyValue::new(n.trim(), v.trim());
        kv.enabled = enabled;
        out.push(kv);
    }
    Ok(out)
}

/// Multipart lines: `name=value`, `name=@path` for files, `name=\@text` for a literal `@`.
fn parse_form_lines(text: &str) -> Result<Vec<FormField>, String> {
    Ok(parse_kv_lines(text, "Multipart")?
        .into_iter()
        .map(|kv| {
            let mut f = if let Some(path) = kv.value.strip_prefix('@') {
                FormField::file(kv.name, path.trim())
            } else if let Some(rest) = kv.value.strip_prefix("\\@") {
                FormField::text(kv.name, format!("@{rest}"))
            } else {
                FormField::text(kv.name, kv.value)
            };
            f.enabled = kv.enabled;
            f
        })
        .collect())
}

fn form_lines(fields: &[FormField]) -> String {
    let list: Vec<KeyValue> = fields
        .iter()
        .map(|f| KeyValue {
            name: f.name.clone(),
            value: if f.file {
                format!("@{}", f.value)
            } else if f.value.starts_with('@') {
                format!("\\{}", f.value)
            } else {
                f.value.clone()
            },
            enabled: f.enabled,
        })
        .collect();
    kv_lines(&list, "=")
}

fn kv_lines(list: &[KeyValue], sep: &str) -> String {
    let mut out = String::new();
    for kv in list {
        if !kv.enabled {
            out.push_str("# ");
        }
        out.push_str(&kv.name);
        out.push_str(sep);
        out.push_str(&kv.value);
        out.push('\n');
    }
    out
}

impl RequestPanel {
    /// Shows a section by its tab position and focuses its editor, if it has one.
    pub fn show_section(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let section = match ix {
            0 => Section::Params,
            1 => Section::Headers,
            2 => Section::Body,
            3 => Section::Auth,
            4 => Section::Settings,
            5 => Section::Docs,
            6 if !self.examples.is_empty() => Section::Examples,
            _ => return,
        };
        self.section = section;
        match section {
            Section::Params => self.params.update(cx, |e, cx| e.focus(window, cx)),
            Section::Headers => self.headers.update(cx, |e, cx| e.focus(window, cx)),
            Section::Body => match self.body_mode {
                BodyMode::None => {}
                BodyMode::Binary => self.body_file.update(cx, |e, cx| e.focus(window, cx)),
                _ => self.body.update(cx, |e, cx| e.focus(window, cx)),
            },
            _ => {}
        }
        cx.notify();
    }
}

impl Render for RequestPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let tab_ix = self.section as usize;
        let content = match self.section {
            Section::Params => self.render_params(cx),
            Section::Headers => {
                Self::render_lines(&self.headers, "One header per line: Name: value", cx)
            }
            Section::Body => self.render_body(cx),
            Section::Auth => self.auth.clone().into_any_element(),
            Section::Settings => self.render_settings(cx),
            Section::Docs => self.render_docs(cx),
            Section::Examples => self.render_examples(cx),
        };
        let has_docs = !self.description.read(cx).value().trim().is_empty();
        // Counts like the response's "Headers 3", so a glance shows what is set.
        let counted = |name: &str, n: usize| {
            if n == 0 {
                name.to_string()
            } else {
                format!("{name} {n}")
            }
        };
        let params_label = counted(
            "Params",
            active_lines(&self.params.read(cx).value()) + self.path_vars.len(),
        );
        let headers_label = counted("Headers", active_lines(&self.headers.read(cx).value()));
        let example_count = self.examples.len();
        let body_label = match self.body_mode {
            BodyMode::None => "Body".to_string(),
            m => format!("Body · {}", m.label().split(' ').next().unwrap_or("")),
        };
        let auth_label = match self.auth.read(cx).short_label() {
            None => "Auth".to_string(),
            Some(m) => format!("Auth · {m}"),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .px_2()
                    .h(px(32.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        TabBar::new("request-tabs")
                            .underline()
                            .xsmall()
                            .selected_index(tab_ix)
                            .child(Tab::new().label(params_label))
                            .child(Tab::new().label(headers_label))
                            .child(Tab::new().label(body_label))
                            .child(Tab::new().label(auth_label))
                            .child(Tab::new().label(if self.verify_tls {
                                "Settings"
                            } else {
                                "Settings ⚠"
                            }))
                            .child(Tab::new().label(if has_docs { "Docs ●" } else { "Docs" }))
                            .when(example_count > 0, |bar| {
                                bar.child(Tab::new().label(format!("Examples {example_count}")))
                            })
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.section = match ix {
                                    0 => Section::Params,
                                    1 => Section::Headers,
                                    2 => Section::Body,
                                    3 => Section::Auth,
                                    4 => Section::Settings,
                                    5 => Section::Docs,
                                    _ => Section::Examples,
                                };
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}

/// Lines that are sent: not blank and not disabled with `#`.
fn active_lines(text: &str) -> usize {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    // The Kit glob re-exports GPUI's `test` attribute; use the standard one.
    use core::prelude::v1::test;

    #[test]
    fn counts_active_lines() {
        assert_eq!(active_lines(""), 0);
        assert_eq!(active_lines("a=1\n\n  # b=2\nc=3\n"), 2);
    }

    #[test]
    fn form_lines_round_trip() {
        let fields = vec![
            FormField::text("note", "hi"),
            FormField::file("image", "/tmp/a b.png"),
            FormField::text("at", "@home"),
        ];
        assert_eq!(
            form_lines(&fields),
            "note=hi\nimage=@/tmp/a b.png\nat=\\@home\n"
        );
        assert_eq!(parse_form_lines(&form_lines(&fields)).unwrap(), fields);
    }

    #[test]
    fn kv_line_round_trip() {
        let kv = parse_kv_lines(
            "a=1\n\n b = two words \n# off=x\n# just a comment\nc=",
            "Form",
        )
        .unwrap();
        let mut off = KeyValue::new("off", "x");
        off.enabled = false;
        assert_eq!(
            kv,
            vec![
                KeyValue::new("a", "1"),
                KeyValue::new("b", "two words"),
                off,
                KeyValue::new("c", "")
            ]
        );
        assert_eq!(parse_kv_lines(&kv_lines(&kv, "="), "Form").unwrap(), kv);
        assert!(parse_kv_lines("novalue", "Form").is_err());
    }
}
