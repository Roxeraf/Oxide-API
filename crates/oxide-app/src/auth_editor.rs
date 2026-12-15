//! Auth editor shared by the request panel and the collection/folder
//! settings dialog: inherit, none, bearer, basic, API key and OAuth 2.0
//! (with token status and "Get new token").

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{
    ApiKeyLocation, Auth, ClientAuthentication, KeyValue, OAuth2, OAuth2Grant, RequestSettings,
    TokenPlacement, Variables,
};
use oxide_http::TokenStatus;

use crate::Services;

/// Variables the auth is resolved with (the tab's collection and environment).
pub type VarsFn = Rc<dyn Fn(&App) -> Variables>;

/// Emitted whenever the user changes anything.
pub struct AuthEdited;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Inherit,
    None,
    Bearer,
    Basic,
    ApiKey,
    OAuth2,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Inherit => "Inherit",
            Mode::None => "No Auth",
            Mode::Bearer => "Bearer",
            Mode::Basic => "Basic",
            Mode::ApiKey => "API Key",
            Mode::OAuth2 => "OAuth 2.0",
        }
    }
}

pub struct AuthEditor {
    services: Services,
    vars: Option<VarsFn>,
    mode: Mode,
    allow_inherit: bool,
    /// What `Inherit` currently resolves to, e.g. `OAuth 2.0 from collection "Shop"`.
    inherit_hint: Option<SharedString>,
    bearer_token: Entity<InputState>,
    basic_user: Entity<InputState>,
    basic_pass: Entity<InputState>,
    api_key_name: Entity<InputState>,
    api_key_value: Entity<InputState>,
    api_key_in_query: bool,
    grant: OAuth2Grant,
    token_url: Entity<InputState>,
    client_id: Entity<InputState>,
    client_secret: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    scope: Entity<InputState>,
    header_prefix: Entity<InputState>,
    client_in_body: bool,
    token_in_query: bool,
    /// Token request parameters have no editor; they are kept as loaded.
    extra_params: Vec<KeyValue>,
    fetching: bool,
    /// Result of the last "Get new token": text and whether it failed.
    token_message: Option<(SharedString, bool)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AuthEdited> for AuthEditor {}

impl AuthEditor {
    pub fn new(
        services: Services,
        allow_inherit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
        let token_url = input(
            "https://auth.example.com/oauth/token or {{base_url}}/token",
            window,
            cx,
        );
        let client_id = input("Client ID", window, cx);
        let client_secret = secret("Client secret or {{variable}} (optional)", window, cx);
        let username = input("Username or {{variable}}", window, cx);
        let password = secret("Password or {{variable}}", window, cx);
        let scope = input("Space-separated scopes (optional)", window, cx);
        let header_prefix = cx.new(|cx| InputState::new(window, cx).default_value("Bearer"));

        let mut subscriptions = Vec::new();
        for e in [
            &bearer_token,
            &basic_user,
            &basic_pass,
            &api_key_name,
            &api_key_value,
            &token_url,
            &client_id,
            &client_secret,
            &username,
            &password,
            &scope,
            &header_prefix,
        ] {
            subscriptions.push(cx.subscribe(e, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.token_message = None;
                    cx.emit(AuthEdited);
                    cx.notify();
                }
            }));
        }
        Self {
            services,
            vars: None,
            mode: Mode::None,
            allow_inherit,
            inherit_hint: None,
            bearer_token,
            basic_user,
            basic_pass,
            api_key_name,
            api_key_value,
            api_key_in_query: false,
            grant: OAuth2Grant::Password,
            token_url,
            client_id,
            client_secret,
            username,
            password,
            scope,
            header_prefix,
            client_in_body: false,
            token_in_query: false,
            extra_params: Vec::new(),
            fetching: false,
            token_message: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_vars(&mut self, vars: VarsFn) {
        self.vars = Some(vars);
    }

    pub fn set_inherit_hint(&mut self, hint: Option<String>, cx: &mut Context<Self>) {
        self.inherit_hint = hint.map(Into::into);
        cx.notify();
    }

    /// Short label for the request panel's tab.
    pub fn short_label(&self) -> Option<&'static str> {
        match self.mode {
            Mode::None => None,
            m => Some(m.label()),
        }
    }

    /// Replaces every field (no `AuthEdited` event).
    pub fn load(&mut self, auth: &Auth, window: &mut Window, cx: &mut Context<Self>) {
        let set = |e: &Entity<InputState>, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            e.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
        };
        self.token_message = None;
        self.mode = match auth {
            Auth::Inherit if self.allow_inherit => Mode::Inherit,
            Auth::None | Auth::Inherit => Mode::None,
            Auth::Bearer { token } => {
                set(&self.bearer_token, token, window, cx);
                Mode::Bearer
            }
            Auth::Basic { username, password } => {
                set(&self.basic_user, username, window, cx);
                set(&self.basic_pass, password, window, cx);
                Mode::Basic
            }
            Auth::ApiKey {
                name,
                value,
                location,
            } => {
                set(&self.api_key_name, name, window, cx);
                set(&self.api_key_value, value, window, cx);
                self.api_key_in_query = *location == ApiKeyLocation::Query;
                Mode::ApiKey
            }
            Auth::OAuth2(o) => {
                self.grant = o.grant;
                set(&self.token_url, &o.token_url, window, cx);
                set(&self.client_id, &o.client_id, window, cx);
                set(&self.client_secret, &o.client_secret, window, cx);
                set(&self.username, &o.username, window, cx);
                set(&self.password, &o.password, window, cx);
                set(&self.scope, &o.scope, window, cx);
                set(&self.header_prefix, &o.header_prefix, window, cx);
                self.client_in_body = o.client_authentication == ClientAuthentication::Body;
                self.token_in_query = o.add_token_to == TokenPlacement::Query;
                self.extra_params = o.extra_params.clone();
                Mode::OAuth2
            }
        };
        cx.notify();
    }

    fn oauth2(&self, cx: &App) -> OAuth2 {
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();
        OAuth2 {
            grant: self.grant,
            token_url: val(&self.token_url).trim().to_string(),
            client_id: val(&self.client_id),
            client_secret: val(&self.client_secret),
            username: val(&self.username),
            password: val(&self.password),
            scope: val(&self.scope),
            client_authentication: if self.client_in_body {
                ClientAuthentication::Body
            } else {
                ClientAuthentication::BasicHeader
            },
            add_token_to: if self.token_in_query {
                TokenPlacement::Query
            } else {
                TokenPlacement::Header
            },
            header_prefix: val(&self.header_prefix).trim().to_string(),
            extra_params: self.extra_params.clone(),
        }
    }

    pub fn auth(&self, cx: &App) -> Auth {
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();
        match self.mode {
            Mode::Inherit => Auth::Inherit,
            Mode::None => Auth::None,
            Mode::Bearer => Auth::Bearer {
                token: val(&self.bearer_token),
            },
            Mode::Basic => Auth::Basic {
                username: val(&self.basic_user),
                password: val(&self.basic_pass),
            },
            Mode::ApiKey => Auth::ApiKey {
                name: val(&self.api_key_name),
                value: val(&self.api_key_value),
                location: if self.api_key_in_query {
                    ApiKeyLocation::Query
                } else {
                    ApiKeyLocation::Header
                },
            },
            Mode::OAuth2 => Auth::OAuth2(self.oauth2(cx)),
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.token_message = None;
        cx.emit(AuthEdited);
        cx.notify();
    }

    fn token_status(&self, cx: &App) -> Result<TokenStatus, String> {
        let vars = self.vars.as_ref().map(|f| f(cx)).unwrap_or_default();
        let cfg = oxide_core::resolve_oauth2(&self.oauth2(cx), &vars).map_err(|e| e.to_string())?;
        Ok(self.services.tokens.status(&cfg.cache_key()))
    }

    fn get_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vars = self.vars.as_ref().map(|f| f(cx)).unwrap_or_default();
        let cfg = match oxide_core::resolve_oauth2(&self.oauth2(cx), &vars) {
            Ok(c) => c,
            Err(e) => {
                self.token_message = Some((e.to_string().into(), true));
                cx.notify();
                return;
            }
        };
        self.fetching = true;
        self.token_message = None;
        cx.notify();
        let (tx, rx) = futures_channel::oneshot::channel();
        let engine = self.services.engine.clone();
        let tokens = self.services.tokens.clone();
        self.services.runtime.spawn(async move {
            let r = engine
                .fetch_token(
                    &cfg,
                    &RequestSettings::default(),
                    &tokens,
                    oxide_http::CancellationToken::new(),
                )
                .await;
            let _ = tx.send(r);
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.fetching = false;
                this.token_message = Some(match result {
                    Ok(Ok(t)) => (
                        match t.remaining() {
                            Some(d) => format!(
                                "New token received, valid for {}.",
                                oxide_core::format::human_duration(d)
                            ),
                            None => "New token received (the server did not say when it expires)."
                                .into(),
                        }
                        .into(),
                        false,
                    ),
                    Ok(Err(e)) => {
                        let mut text = format!("{}. {}", e.title, e.explanation);
                        if let Some(h) = e.hints.first() {
                            text.push(' ');
                            text.push_str(h);
                        }
                        (text.into(), true)
                    }
                    Err(_) => ("The token request was interrupted.".into(), true),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_oauth2(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_3()
                .child(div().w(px(130.)).text_sm().text_color(muted).child(label))
                .child(div().w(px(380.)).child(Input::new(input).small()))
        };
        let status = match self.token_status(cx) {
            Ok(TokenStatus::None) => (
                "No token yet. It is fetched automatically when a request is sent.".to_string(),
                muted,
            ),
            Ok(TokenStatus::Valid(Some(d))) => {
                (format!("Token valid for {}.", remaining(d)), theme.success)
            }
            Ok(TokenStatus::Valid(None)) => {
                ("Token present (no expiry given).".into(), theme.success)
            }
            Ok(TokenStatus::Expired) => (
                "Token expired; a new one is fetched when a request is sent.".into(),
                muted,
            ),
            Err(e) => (e, theme.warning),
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .child(div().w(px(130.)).text_sm().text_color(muted).child("Grant type"))
                    .child(
                        TabBar::new("oauth-grant")
                            .segmented()
                            .xsmall()
                            .selected_index(match self.grant {
                                OAuth2Grant::Password => 0,
                                OAuth2Grant::ClientCredentials => 1,
                            })
                            .child(Tab::new().label(OAuth2Grant::Password.label()))
                            .child(Tab::new().label(OAuth2Grant::ClientCredentials.label()))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                this.grant = if *ix == 0 {
                                    OAuth2Grant::Password
                                } else {
                                    OAuth2Grant::ClientCredentials
                                };
                                this.changed(cx);
                            })),
                    ),
            )
            .child(field("Token URL", &self.token_url))
            .child(field("Client ID", &self.client_id))
            .child(field("Client secret", &self.client_secret))
            .when(self.grant == OAuth2Grant::Password, |el| {
                el.child(field("Username", &self.username))
                    .child(field("Password", &self.password))
            })
            .child(field("Scope", &self.scope))
            .child(field("Header prefix", &self.header_prefix))
            .child(
                Checkbox::new("client-in-body")
                    .label("Send client ID and secret in the request body (default: Basic Auth header)")
                    .checked(self.client_in_body)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.client_in_body = *checked;
                        this.changed(cx);
                    })),
            )
            .child(
                Checkbox::new("token-in-query")
                    .label("Send the token as access_token query parameter (default: Authorization header)")
                    .checked(self.token_in_query)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.token_in_query = *checked;
                        this.changed(cx);
                    })),
            )
            .when(!self.extra_params.is_empty(), |el| {
                el.child(div().text_xs().text_color(muted).child(format!(
                    "Also sent to the token endpoint: {}",
                    self.extra_params
                        .iter()
                        .filter(|p| p.enabled)
                        .map(|p| p.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            })
            .child(
                h_flex()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("get-token")
                            .small()
                            .label(if self.fetching { "Getting token…" } else { "Get new token" })
                            .disabled(self.fetching)
                            .on_click(cx.listener(|this, _, window, cx| this.get_token(window, cx))),
                    )
                    .child(
                        Button::new("clear-token")
                            .small()
                            .ghost()
                            .label("Clear token")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let vars = this.vars.as_ref().map(|f| f(cx)).unwrap_or_default();
                                if let Ok(cfg) = oxide_core::resolve_oauth2(&this.oauth2(cx), &vars) {
                                    this.services.tokens.remove(&cfg.cache_key());
                                }
                                this.token_message = None;
                                cx.notify();
                            })),
                    )
                    .child(div().text_sm().text_color(status.1).child(status.0)),
            )
            .when_some(self.token_message.clone(), |el, (msg, failed)| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(if failed { theme.danger } else { theme.success })
                        .child(msg),
                )
            })
            .into_any_element()
    }
}

impl Render for AuthEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_3()
                .child(div().w(px(130.)).text_sm().text_color(muted).child(label))
                .child(div().w(px(380.)).child(Input::new(input).small()))
        };
        let modes: Vec<Mode> = [
            Mode::Inherit,
            Mode::None,
            Mode::Bearer,
            Mode::Basic,
            Mode::ApiKey,
            Mode::OAuth2,
        ]
        .into_iter()
        .filter(|m| self.allow_inherit || *m != Mode::Inherit)
        .collect();
        let selected = modes.iter().position(|m| *m == self.mode).unwrap_or(0);
        let content = match self.mode {
            Mode::Inherit => div()
                .text_sm()
                .text_color(muted)
                .child(self.inherit_hint.clone().unwrap_or_else(|| {
                    "Uses the auth of the folder or collection it is in.".into()
                }))
                .into_any_element(),
            Mode::None => div()
                .text_sm()
                .text_color(muted)
                .child("No authentication. Headers from the Headers tab are still sent.")
                .into_any_element(),
            Mode::Bearer => v_flex()
                .gap_2()
                .child(field("Token", &self.bearer_token))
                .into_any_element(),
            Mode::Basic => v_flex()
                .gap_2()
                .child(field("Username", &self.basic_user))
                .child(field("Password", &self.basic_pass))
                .into_any_element(),
            Mode::ApiKey => v_flex()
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
            Mode::OAuth2 => self.render_oauth2(cx),
        };
        v_flex()
            .id("auth-editor")
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_3()
            .child(
                TabBar::new("auth-mode")
                    .segmented()
                    .xsmall()
                    .selected_index(selected)
                    .children(modes.iter().map(|m| Tab::new().label(m.label())))
                    .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                        if let Some(m) = modes.get(*ix) {
                            this.mode = *m;
                            this.changed(cx);
                        }
                    })),
            )
            .child(content)
            .when(self.mode != Mode::Inherit && self.mode != Mode::None, |el| {
                el.child(div().text_xs().text_color(muted).child(
                    "Prefer {{variables}} from a secret environment variable. Values typed here are saved \
                     to the OS credential store, never to collection files, history or logs. \
                     OAuth 2.0 tokens are kept in memory only.",
                ))
            })
    }
}

/// "45 s", "12 min", "3 h 5 min".
fn remaining(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match s {
        0..120 => format!("{s} s"),
        120..7200 => format!("{} min", s / 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::remaining;
    use core::prelude::v1::test;
    use std::time::Duration;

    #[test]
    fn remaining_is_readable() {
        assert_eq!(remaining(Duration::from_millis(118_030)), "118 s");
        assert_eq!(remaining(Duration::from_secs(3599)), "59 min");
        assert_eq!(remaining(Duration::from_secs(3 * 3600 + 300)), "3 h 5 min");
    }
}
