//! Request editor: headers, body, auth and settings. The method and URL live
//! in the workspace's request bar.

use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    checkbox::Checkbox,
    h_flex,
    input::{Editor, EditorState, Input, InputState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{ApiKeyLocation, Auth, Body, KeyValue, RequestSettings};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestTab {
    Headers,
    Body,
    Auth,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyMode {
    None,
    Json,
    Xml,
    Text,
    Form,
}

impl BodyMode {
    const ALL: [BodyMode; 5] = [
        BodyMode::None,
        BodyMode::Json,
        BodyMode::Xml,
        BodyMode::Text,
        BodyMode::Form,
    ];
    fn label(self) -> &'static str {
        match self {
            BodyMode::None => "None",
            BodyMode::Json => "JSON",
            BodyMode::Xml => "XML",
            BodyMode::Text => "Text",
            BodyMode::Form => "Form URL-encoded",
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

pub struct RequestPanel {
    tab: RequestTab,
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
}

/// The parts of a request this panel owns.
pub struct RequestParts {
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
        Self {
            tab: RequestTab::Headers,
            headers,
            body_mode: BodyMode::None,
            body,
            auth_mode: AuthMode::None,
            bearer_token: secret("Token or {{variable}}", window, cx),
            basic_user: input("Username", window, cx),
            basic_pass: secret("Password", window, cx),
            api_key_name: cx.new(|cx| InputState::new(window, cx).default_value("X-API-Key")),
            api_key_value: secret("Key value", window, cx),
            api_key_in_query: false,
            timeout_ms: cx.new(|cx| InputState::new(window, cx).default_value("30000")),
            follow_redirects: true,
            verify_tls: true,
        }
    }

    /// Collects the panel's fields, validating what can be validated locally.
    pub fn parts(&self, cx: &App) -> Result<RequestParts, String> {
        let headers = oxide_core::model::parse_header_lines(&self.headers.read(cx).value())
            .map_err(|e| e.to_string())?;
        let text = self.body.read(cx).value().to_string();
        let body = match self.body_mode {
            BodyMode::None => Body::None,
            BodyMode::Json => Body::Json(text),
            BodyMode::Xml => Body::Xml(text),
            BodyMode::Text => Body::Text(text),
            BodyMode::Form => Body::FormUrlEncoded(parse_form_lines(&text)?),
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
            ..RequestSettings::default()
        };
        Ok(RequestParts {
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
        cx.notify();
    }

    fn render_headers(&self) -> AnyElement {
        Editor::new(&self.headers).h_full().into_any_element()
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
                BodyMode::Form => v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .px_3()
                            .text_xs()
                            .text_color(muted)
                            .child("One field per line: name=value"),
                    )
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
                        cx.notify();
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
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            })
            .child(div().text_xs().text_color(muted).child(
                "Credentials are kept in memory only (not saved to disk) and never written to logs.",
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
                    .label("Follow redirects (max 10)")
                    .checked(self.follow_redirects)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.follow_redirects = *checked;
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("verify-tls")
                    .label("Verify TLS certificates")
                    .checked(self.verify_tls)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.verify_tls = *checked;
                        cx.notify();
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

fn parse_form_lines(text: &str) -> Result<Vec<KeyValue>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(ix, l)| {
            let (n, v) = l
                .split_once('=')
                .ok_or_else(|| format!("Form line {}: expected name=value", ix + 1))?;
            Ok(KeyValue::new(n.trim(), v.trim()))
        })
        .collect()
}

impl Render for RequestPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let tab_ix = self.tab as usize;
        let content = match self.tab {
            RequestTab::Headers => self.render_headers(),
            RequestTab::Body => self.render_body(cx),
            RequestTab::Auth => self.render_auth(cx),
            RequestTab::Settings => self.render_settings(cx),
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
                            .child(Tab::new().label("Headers"))
                            .child(Tab::new().label(body_label))
                            .child(Tab::new().label(auth_label))
                            .child(Tab::new().label(if self.verify_tls {
                                "Settings"
                            } else {
                                "Settings ⚠"
                            }))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.tab = match ix {
                                    0 => RequestTab::Headers,
                                    1 => RequestTab::Body,
                                    2 => RequestTab::Auth,
                                    _ => RequestTab::Settings,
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
    fn form_lines() {
        let kv = parse_form_lines("a=1\n\n b = two words \nc=").unwrap();
        assert_eq!(
            kv,
            vec![
                KeyValue::new("a", "1"),
                KeyValue::new("b", "two words"),
                KeyValue::new("c", "")
            ]
        );
        assert!(parse_form_lines("novalue").is_err());
    }
}
