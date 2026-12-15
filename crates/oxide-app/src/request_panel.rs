//! Request editor: query parameters, headers, body, auth and settings. The
//! method and URL live in the tab's request bar.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{ApiKeyLocation, Auth, Body, KeyValue, RequestSettings, RequestSpec};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Params,
    Headers,
    Body,
    Auth,
    Settings,
}

/// Emitted whenever the user changes anything in the panel.
pub struct Edited;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    None,
    Json,
    Xml,
    Text,
    Form,
    Multipart,
}

impl BodyMode {
    const ALL: [BodyMode; 6] = [
        BodyMode::None,
        BodyMode::Json,
        BodyMode::Xml,
        BodyMode::Text,
        BodyMode::Form,
        BodyMode::Multipart,
    ];
    fn label(self) -> &'static str {
        match self {
            BodyMode::None => "None",
            BodyMode::Json => "JSON",
            BodyMode::Xml => "XML",
            BodyMode::Text => "Text",
            BodyMode::Form => "Form URL-encoded",
            BodyMode::Multipart => "Multipart",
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthMode {
    None,
    Bearer,
    Basic,
    ApiKey,
}

impl AuthMode {
    const ALL: [AuthMode; 4] = [
        AuthMode::None,
        AuthMode::Bearer,
        AuthMode::Basic,
        AuthMode::ApiKey,
    ];
    fn label(self) -> &'static str {
        match self {
            AuthMode::None => "No Auth",
            AuthMode::Bearer => "Bearer Token",
            AuthMode::Basic => "Basic Auth",
            AuthMode::ApiKey => "API Key",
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
    auth_mode: AuthMode,
    bearer_token: Entity<InputState>,
    basic_user: Entity<InputState>,
    basic_pass: Entity<InputState>,
    api_key_name: Entity<InputState>,
    api_key_value: Entity<InputState>,
    api_key_in_query: bool,
    timeout_ms: Entity<InputState>,
    follow_redirects: bool,
    verify_tls: bool,
    /// Settings without an editor here (max redirects, body limit) are kept as loaded.
    base_settings: RequestSettings,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<Edited> for RequestPanel {}

/// The parts of a request this panel owns.
pub struct RequestParts {
    pub path_vars: Vec<KeyValue>,
    pub query: Vec<KeyValue>,
    pub headers: Vec<KeyValue>,
    pub body: Body,
    pub auth: Auth,
    pub settings: RequestSettings,
}

impl RequestPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let secret = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(true)
            })
        };
        let bearer_token = secret("Token or {{variable}}", window, cx);
        let basic_user = input("Username", window, cx);
        let basic_pass = secret("Password or {{variable}}", window, cx);
        let api_key_name = cx.new(|cx| InputState::new(window, cx).default_value("X-API-Key"));
        let api_key_value = secret("Key value or {{variable}}", window, cx);
        let timeout_ms = cx.new(|cx| InputState::new(window, cx).default_value("30000"));

        let mut subscriptions = Vec::new();
        for e in [&params, &headers, &body] {
            subscriptions.push(cx.subscribe(e, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.emit(Edited);
                }
            }));
        }
        for e in [
            &bearer_token,
            &basic_user,
            &basic_pass,
            &api_key_name,
            &api_key_value,
            &timeout_ms,
        ] {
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
            auth_mode: AuthMode::None,
            bearer_token,
            basic_user,
            basic_pass,
            api_key_name,
            api_key_value,
            api_key_in_query: false,
            timeout_ms,
            follow_redirects: true,
            verify_tls: true,
            base_settings: RequestSettings::default(),
            _subscriptions: subscriptions,
        }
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
            Body::Multipart(kv) => (BodyMode::Multipart, kv_lines(kv, "=")),
        };
        self.body_mode = mode;
        self.body.update(cx, |e, cx| {
            e.set_highlighter(mode.language(), cx);
            e.set_value(text, window, cx);
        });
        self.auth_mode = AuthMode::None;
        match &spec.auth {
            Auth::None => {}
            Auth::Bearer { token } => {
                self.auth_mode = AuthMode::Bearer;
                set(&self.bearer_token, token, window, cx);
            }
            Auth::Basic { username, password } => {
                self.auth_mode = AuthMode::Basic;
                set(&self.basic_user, username, window, cx);
                set(&self.basic_pass, password, window, cx);
            }
            Auth::ApiKey {
                name,
                value,
                location,
            } => {
                self.auth_mode = AuthMode::ApiKey;
                set(&self.api_key_name, name, window, cx);
                set(&self.api_key_value, value, window, cx);
                self.api_key_in_query = *location == ApiKeyLocation::Query;
            }
        }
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
        } else if self.auth_mode != AuthMode::None {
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
            BodyMode::Multipart => Body::Multipart(parse_kv_lines(&text, "Multipart")?),
        };
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let auth = match self.auth_mode {
            AuthMode::None => Auth::None,
            AuthMode::Bearer => Auth::Bearer {
                token: val(&self.bearer_token),
            },
            AuthMode::Basic => Auth::Basic {
                username: val(&self.basic_user),
                password: val(&self.basic_pass),
            },
            AuthMode::ApiKey => Auth::ApiKey {
                name: val(&self.api_key_name),
                value: val(&self.api_key_value),
                location: if self.api_key_in_query {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
        };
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
                BodyMode::Form | BodyMode::Multipart => v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().px_3().text_xs().text_color(muted).child(
                        "One text field per line: name=value. File fields are not supported yet.",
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

    fn render_auth(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_3()
                .child(div().w(px(110.)).text_sm().text_color(muted).child(label))
                .child(div().w(px(360.)).child(Input::new(input).small()))
        };
        v_flex()
            .p_3()
            .gap_3()
            .child(
                TabBar::new("auth-mode")
                    .segmented()
                    .xsmall()
                    .selected_index(AuthMode::ALL.iter().position(|m| *m == self.auth_mode).unwrap_or(0))
                    .children(AuthMode::ALL.iter().map(|m| Tab::new().label(m.label())))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.auth_mode = AuthMode::ALL[*ix];
                        this.changed(cx);
                    })),
            )
            .child(match self.auth_mode {
                AuthMode::None => div()
                    .text_sm()
                    .text_color(muted)
                    .child("No authentication. Headers from the Headers tab are still sent.")
                    .into_any_element(),
                AuthMode::Bearer => v_flex().gap_2().child(field("Token", &self.bearer_token)).into_any_element(),
                AuthMode::Basic => v_flex()
                    .gap_2()
                    .child(field("Username", &self.basic_user))
                    .child(field("Password", &self.basic_pass))
                    .into_any_element(),
                AuthMode::ApiKey => v_flex()
                    .gap_2()
                    .child(field("Key name", &self.api_key_name))
                    .child(field("Value", &self.api_key_value))
                    .child(
                        Checkbox::new("api-key-in-query")
                            .label("Send as query parameter instead of header")
                            .checked(self.api_key_in_query)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.api_key_in_query = *checked;
                                this.changed(cx);
                            })),
                    )
                    .into_any_element(),
            })
            .child(div().text_xs().text_color(muted).child(
                "Prefer {{variables}} from a secret environment variable. Values typed here are saved \
                 to the OS credential store, never to collection files, history or logs.",
            ))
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
            Section::Auth => self.render_auth(cx),
            Section::Settings => self.render_settings(cx),
        };
        let body_label = match self.body_mode {
            BodyMode::None => "Body".to_string(),
            m => format!("Body · {}", m.label().split(' ').next().unwrap_or("")),
        };
        let auth_label = match self.auth_mode {
            AuthMode::None => "Auth".to_string(),
            m => format!("Auth · {}", m.label().split(' ').next().unwrap_or("")),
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
                            .child(Tab::new().label("Params"))
                            .child(Tab::new().label("Headers"))
                            .child(Tab::new().label(body_label))
                            .child(Tab::new().label(auth_label))
                            .child(Tab::new().label(if self.verify_tls {
                                "Settings"
                            } else {
                                "Settings ⚠"
                            }))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.section = match ix {
                                    0 => Section::Params,
                                    1 => Section::Headers,
                                    2 => Section::Body,
                                    3 => Section::Auth,
                                    _ => Section::Settings,
                                };
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // The Kit glob re-exports GPUI's `test` attribute; use the standard one.
    use core::prelude::v1::test;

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
