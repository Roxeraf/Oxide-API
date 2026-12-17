//! Auth editor shared by the request panel and the collection/folder
//! settings dialog: inherit, none, bearer, basic, API key and OAuth 2.0
//! (with token status and a manual token request).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IndexPath, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectItem, SelectState},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{
    ApiKeyLocation, Auth, ClientAuthentication, KeyValue, OAuth2, OAuth2Grant, RequestSettings,
    ResolveError, ResolvedOAuth2, TokenPlacement, Variables,
};
use oxide_http::{CancellationToken, TokenStatus};

use crate::{Services, style};

/// Variables the auth is resolved with (the tab's collection and environment).
pub type VarsFn = Rc<dyn Fn(&App) -> Variables>;
pub type SourceSettings = Rc<dyn Fn(&mut Window, &mut App)>;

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
            Mode::Bearer => "Bearer token",
            Mode::Basic => "Basic auth",
            Mode::ApiKey => "API Key",
            Mode::OAuth2 => "OAuth 2.0",
        }
    }
    fn help(self) -> &'static str {
        match self {
            Self::Inherit => {
                "Edit the parent collection or folder settings to update every request that inherits from it."
            }
            Self::None => "Oxide adds no credentials. Headers you set manually are still sent.",
            Self::Bearer => "Sends the token in the Authorization header.",
            Self::Basic => {
                "Sends the username and password in the Authorization header. Use HTTPS."
            }
            Self::ApiKey => "Choose the key name and where your API expects it.",
            Self::OAuth2 => {
                "Oxide gets an access token from your provider and applies it to the request."
            }
        }
    }
}

impl SelectItem for Mode {
    type Value = Self;

    fn title(&self) -> SharedString {
        self.label().into()
    }

    fn value(&self) -> &Self {
        self
    }
}

pub struct AuthEditor {
    services: Services,
    vars: Option<VarsFn>,
    mode: Mode,
    auth_type: Entity<SelectState<Vec<Mode>>>,
    allow_inherit: bool,
    /// What `Inherit` currently resolves to, e.g. `OAuth 2.0 from collection "Shop"`.
    inherit_hint: Option<SharedString>,
    source_settings: Option<SourceSettings>,
    bearer_token: Entity<InputState>,
    basic_user: Entity<InputState>,
    basic_pass: Entity<InputState>,
    api_key_name: Entity<InputState>,
    api_key_value: Entity<InputState>,
    api_key_in_query: bool,
    grant: OAuth2Grant,
    token_url: Entity<InputState>,
    authorization_url: Entity<InputState>,
    redirect_url: Entity<InputState>,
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
    show_advanced: bool,
    token_attempt: u64,
    token_request: Option<CancellationToken>,
    token_error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for AuthEditor {
    fn drop(&mut self) {
        self.cancel_token();
    }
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
        let token_url = input("https://auth.example.com/oauth/token", window, cx);
        let authorization_url = input("https://auth.example.com/authorize", window, cx);
        let redirect_url = input("http://127.0.0.1:8789/oauth/callback", window, cx);
        let client_id = input("Client ID", window, cx);
        let client_secret = secret("Secret or {{variable}}", window, cx);
        let username = input("Username or {{variable}}", window, cx);
        let password = secret("Password or {{variable}}", window, cx);
        let scope = input("Space-separated scopes (optional)", window, cx);
        let header_prefix = cx.new(|cx| InputState::new(window, cx).default_value("Bearer"));

        let modes = [
            Mode::Inherit,
            Mode::None,
            Mode::Bearer,
            Mode::Basic,
            Mode::ApiKey,
            Mode::OAuth2,
        ]
        .into_iter()
        .filter(|mode| allow_inherit || *mode != Mode::Inherit)
        .collect();
        let auth_type = cx.new(|cx| {
            SelectState::new(
                modes,
                Some(IndexPath::new(usize::from(allow_inherit))),
                window,
                cx,
            )
        });
        let mut subscriptions =
            vec![
                cx.subscribe(&auth_type, |this, _, event: &SelectEvent<Vec<Mode>>, cx| {
                    if let SelectEvent::Confirm(Some(mode)) = event
                        && this.mode != *mode
                    {
                        this.mode = *mode;
                        this.changed(cx);
                    }
                }),
            ];
        for e in [
            &bearer_token,
            &basic_user,
            &basic_pass,
            &api_key_name,
            &api_key_value,
            &token_url,
            &authorization_url,
            &redirect_url,
            &client_id,
            &client_secret,
            &username,
            &password,
            &scope,
            &header_prefix,
        ] {
            subscriptions.push(cx.subscribe(e, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.changed(cx);
                }
            }));
        }
        Self {
            services,
            vars: None,
            mode: Mode::None,
            auth_type,
            allow_inherit,
            inherit_hint: None,
            source_settings: None,
            bearer_token,
            basic_user,
            basic_pass,
            api_key_name,
            api_key_value,
            api_key_in_query: false,
            grant: OAuth2Grant::default(),
            token_url,
            authorization_url,
            redirect_url,
            client_id,
            client_secret,
            username,
            password,
            scope,
            header_prefix,
            client_in_body: false,
            token_in_query: false,
            extra_params: Vec::new(),
            show_advanced: false,
            token_attempt: 0,
            token_request: None,
            token_error: None,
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

    pub fn set_source_settings(
        &mut self,
        settings: Option<SourceSettings>,
        cx: &mut Context<Self>,
    ) {
        self.source_settings = settings;
        cx.notify();
    }

    /// Short label for the request panel's tab.
    pub fn short_label(&self) -> Option<&'static str> {
        match self.mode {
            Mode::None => None,
            m => Some(m.label()),
        }
    }

    /// Loads the active authentication method without emitting `AuthEdited`.
    pub fn load(&mut self, auth: &Auth, window: &mut Window, cx: &mut Context<Self>) {
        let set = |e: &Entity<InputState>, v: &str, window: &mut Window, cx: &mut Context<Self>| {
            e.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
        };
        self.cancel_token();
        self.token_error = None;
        self.show_advanced = false;
        for secret in [
            &self.bearer_token,
            &self.basic_pass,
            &self.api_key_value,
            &self.client_secret,
            &self.password,
        ] {
            secret.update(cx, |input, cx| input.set_masked(true, window, cx));
        }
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
                set(&self.authorization_url, &o.authorization_url, window, cx);
                set(&self.redirect_url, &o.redirect_url, window, cx);
                set(&self.client_id, &o.client_id, window, cx);
                set(&self.client_secret, &o.client_secret, window, cx);
                set(&self.username, &o.username, window, cx);
                set(&self.password, &o.password, window, cx);
                set(&self.scope, &o.scope, window, cx);
                set(&self.header_prefix, &o.header_prefix, window, cx);
                self.client_in_body = o.client_authentication == ClientAuthentication::Body;
                self.token_in_query = o.add_token_to == TokenPlacement::Query;
                self.extra_params = o.extra_params.clone();
                self.show_advanced = self.client_in_body
                    || self.token_in_query
                    || o.header_prefix != "Bearer"
                    || o.extra_params.iter().any(|parameter| parameter.enabled);
                Mode::OAuth2
            }
        };
        self.auth_type.update(cx, |select, cx| {
            select.set_selected_value(&self.mode, window, cx)
        });
        cx.notify();
    }

    fn oauth2(&self, cx: &App) -> OAuth2 {
        let val = |e: &Entity<InputState>| e.read(cx).value().to_string();
        OAuth2 {
            grant: self.grant,
            token_url: val(&self.token_url).trim().to_string(),
            authorization_url: val(&self.authorization_url).trim().to_string(),
            redirect_url: val(&self.redirect_url).trim().to_string(),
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

    fn cancel_token(&mut self) {
        if let Some(request) = self.token_request.take() {
            request.cancel();
            self.token_attempt += 1;
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.cancel_token();
        self.token_error = None;
        cx.emit(AuthEdited);
        cx.notify();
    }

    fn resolve_token_settings(&self, cx: &App) -> Result<ResolvedOAuth2, String> {
        let vars = self.vars.as_ref().map(|f| f(cx)).unwrap_or_default();
        oxide_core::resolve_oauth2(&self.oauth2(cx), &vars).map_err(|error| match &error {
            ResolveError::OAuth2(reason) if reason.starts_with("token URL:") => {
                "Enter a valid HTTP or HTTPS token endpoint.".into()
            }
            ResolveError::OAuth2(reason) if reason == "the token URL is empty" => {
                "Enter the token endpoint.".into()
            }
            ResolveError::OAuth2(reason) if reason == "the password grant needs a username" => {
                "Enter the account username.".into()
            }
            _ => error.to_string(),
        })
    }

    fn get_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.token_request.is_some() {
            return;
        }
        let cfg = match self.resolve_token_settings(cx) {
            Ok(cfg) => cfg,
            Err(error) => {
                self.token_error = Some(error.into());
                cx.notify();
                return;
            }
        };
        let browser = if cfg.grant == OAuth2Grant::AuthorizationCodePkce {
            match oxide_http::pkce::BrowserLogin::bind(&cfg) {
                Ok(login) => Some(login),
                Err(message) => {
                    self.token_error = Some(message.into());
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        if let Some(login) = &browser {
            cx.open_url(login.browser_url().as_str());
        }
        let key = cfg.cache_key();
        let cancel = CancellationToken::new();
        self.token_request = Some(cancel.clone());
        self.token_attempt += 1;
        let attempt = self.token_attempt;
        self.token_error = None;
        cx.notify();
        let (tx, rx) = futures_channel::oneshot::channel();
        let engine = self.services.engine.clone();
        let tokens = self.services.tokens.clone();
        self.services.runtime.spawn(async move {
            let explain = |e: oxide_http::HttpError| {
                let mut text = format!("{}. {}", e.title, e.explanation);
                if let Some(hint) = e.hints.first() {
                    text.push(' ');
                    text.push_str(hint);
                }
                text
            };
            let r = match browser {
                Some(login) => match login.completion(cancel.clone()).await {
                    Ok((code, verifier)) => engine
                        .exchange_browser_code(&cfg, &code, &verifier, &tokens, cancel)
                        .await
                        .map_err(explain),
                    Err(message) => Err(message),
                },
                None => engine
                    .fetch_token(&cfg, &RequestSettings::default(), &tokens, cancel)
                    .await
                    .map_err(explain),
            };
            let _ = tx.send(r);
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.token_attempt != attempt {
                    return;
                }
                this.token_request = None;
                if !this
                    .resolve_token_settings(cx)
                    .is_ok_and(|settings| settings.cache_key() == key)
                {
                    cx.notify();
                    return;
                }
                this.token_error = match result {
                    Ok(Ok(_)) => None,
                    Ok(Err(error)) => Some(error.into()),
                    Err(_) => Some("The token request was interrupted.".into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_advanced(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let parameters = self
            .extra_params
            .iter()
            .filter(|field| field.enabled)
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        v_flex()
            .gap_3()
            .py_2()
            .child(
                Button::new("oauth-advanced")
                    .ghost()
                    .small()
                    .icon(if self.show_advanced {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(if self.show_advanced {
                        "Hide advanced settings"
                    } else {
                        "Advanced settings"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_advanced = !this.show_advanced;
                        cx.notify();
                    })),
            )
            .when(self.show_advanced, |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(label("Client authentication", cx))
                        .child(
                            TabBar::new("oauth-client-auth")
                                .segmented()
                                .small()
                                .menu(true)
                                .selected_index(usize::from(self.client_in_body))
                                .child(Tab::new().label("Basic header"))
                                .child(Tab::new().label("Request body"))
                                .on_click(cx.listener(|this, index: &usize, _, cx| {
                                    this.client_in_body = *index == 1;
                                    this.changed(cx);
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(label("Send access token in", cx))
                        .child(
                            TabBar::new("oauth-placement")
                                .segmented()
                                .small()
                                .menu(true)
                                .selected_index(usize::from(self.token_in_query))
                                .child(Tab::new().label("Authorization header"))
                                .child(Tab::new().label("Query parameter"))
                                .on_click(cx.listener(|this, index: &usize, _, cx| {
                                    this.token_in_query = *index == 1;
                                    this.changed(cx);
                                })),
                        ),
                )
                .when(!self.token_in_query, |el| {
                    el.child(field("Header prefix", &self.header_prefix, false, cx))
                })
                .when(!parameters.is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("Imported token parameters · {parameters}")),
                    )
                })
            })
    }

    fn render_token_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let fetching = self.token_request.is_some();
        let resolution = self.resolve_token_settings(cx);
        let token = resolution
            .as_ref()
            .ok()
            .map(|cfg| self.services.tokens.status(&cfg.cache_key()));
        let cached = matches!(token, Some(TokenStatus::Valid(_) | TokenStatus::Expired));
        let (message, color, icon) = if fetching {
            (
                if self.grant == OAuth2Grant::AuthorizationCodePkce {
                    "Complete sign-in in your browser."
                } else {
                    "Contacting the token endpoint…"
                }
                .into(),
                theme.muted_foreground,
                IconName::Clock,
            )
        } else if let Some(error) = &self.token_error {
            (error.to_string(), theme.danger, IconName::CircleAlert)
        } else {
            match token {
                Some(TokenStatus::Valid(Some(duration))) => (
                    format!("Valid for {}", remaining(duration)),
                    theme.success,
                    IconName::Check,
                ),
                Some(TokenStatus::Valid(None)) => {
                    ("Token available".into(), theme.success, IconName::Check)
                }
                Some(TokenStatus::Expired) => (
                    "Expired · renews on Send".into(),
                    theme.warning,
                    IconName::Clock,
                ),
                Some(TokenStatus::None) => (
                    if self.grant == OAuth2Grant::AuthorizationCodePkce {
                        "Browser sign-in required"
                    } else {
                        "Fetched automatically on Send"
                    }
                    .into(),
                    theme.muted_foreground,
                    IconName::KeyRound,
                ),
                None => (
                    resolution.as_ref().unwrap_err().clone(),
                    theme.muted_foreground,
                    IconName::KeyRound,
                ),
            }
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(theme.border)
            .rounded(style::CONTROL_RADIUS)
            .bg(theme.title_bar)
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(144.))
                    .gap_1()
                    .child(label("Access token", cx))
                    .child(
                        h_flex()
                            .items_start()
                            .gap_1p5()
                            .child(Icon::new(icon).size(px(13.)).text_color(color).flex_none())
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(color)
                                    .child(message),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .when(cached && !fetching, |el| {
                        el.child(
                            Button::new("clear-token")
                                .ghost()
                                .small()
                                .label("Clear")
                                .accessibility_label("Clear cached token")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Ok(cfg) = this.resolve_token_settings(cx) {
                                        this.services.tokens.remove(&cfg.cache_key());
                                    }
                                    this.token_error = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(if fetching {
                        Button::new("cancel-token")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_token();
                                this.token_error = None;
                                cx.notify();
                            }))
                    } else {
                        Button::new("get-token")
                            .primary()
                            .small()
                            .label(if self.grant == OAuth2Grant::AuthorizationCodePkce {
                                "Sign in with browser"
                            } else if cached {
                                "Fetch new token"
                            } else {
                                "Fetch token"
                            })
                            .disabled(resolution.is_err())
                            .on_click(cx.listener(|this, _, window, cx| this.get_token(window, cx)))
                    }),
            )
    }

    fn render_oauth2(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(self.render_token_status(cx))
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Grant type", cx))
                    .child(
                        TabBar::new("oauth-grant")
                            .segmented()
                            .small()
                            .menu(true)
                            .selected_index(match self.grant {
                                OAuth2Grant::ClientCredentials => 0,
                                OAuth2Grant::Password => 1,
                                OAuth2Grant::AuthorizationCodePkce => 2,
                            })
                            .child(Tab::new().label("Client credentials"))
                            .child(Tab::new().label("Password"))
                            .child(Tab::new().label("Browser login"))
                            .on_click(cx.listener(|this, index: &usize, _, cx| {
                                this.grant = match *index {
                                    0 => OAuth2Grant::ClientCredentials,
                                    1 => OAuth2Grant::Password,
                                    _ => OAuth2Grant::AuthorizationCodePkce,
                                };
                                this.changed(cx);
                            })),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        if self.grant == OAuth2Grant::Password {
                            "Use when your provider requires an account username and password."
                        } else if self.grant == OAuth2Grant::AuthorizationCodePkce {
                            "Sign in with your provider. Register the loopback redirect URL with its OAuth client."
                        } else {
                            "Use when your provider issues a token to the application itself."
                        },
                    )),
            )
            .when(self.grant == OAuth2Grant::AuthorizationCodePkce, |form| {
                form.child(field("Authorization URL", &self.authorization_url, false, cx))
                    .child(field("Redirect URL", &self.redirect_url, false, cx))
            })
            .child(field("Token endpoint", &self.token_url, false, cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        field("Client ID", &self.client_id, false, cx)
                            .min_w(px(144.))
                            .flex_1()
                            .flex_basis(px(168.)),
                    )
                    .child(
                        field("Client secret", &self.client_secret, true, cx)
                            .min_w(px(144.))
                            .flex_1()
                            .flex_basis(px(168.)),
                    ),
            )
            .when(self.grant == OAuth2Grant::Password, |el| {
                el.child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .child(
                            field("Username", &self.username, false, cx)
                                .min_w(px(144.))
                                .flex_1()
                                .flex_basis(px(168.)),
                        )
                        .child(
                            field("Password", &self.password, true, cx)
                                .min_w(px(144.))
                                .flex_1()
                                .flex_basis(px(168.)),
                        ),
                )
            })
            .child(field("Scopes · optional", &self.scope, false, cx))
            .child(self.render_advanced(cx))
            .into_any_element()
    }
}

fn label(name: &'static str, cx: &App) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().foreground)
        .child(name)
}

fn field(name: &'static str, input: &Entity<InputState>, secret: bool, cx: &App) -> Div {
    v_flex().min_w_0().gap_1().child(label(name, cx)).child(
        Input::new(input)
            .small()
            .aria_label(name)
            .when(secret, |input| input.mask_toggle()),
    )
}

impl Render for AuthEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let content = match self.mode {
            Mode::Inherit => v_flex()
                .gap_2()
                .items_start()
                .child(
                    div()
                        .text_sm()
                        .child(self.inherit_hint.clone().unwrap_or_else(|| {
                            "No parent authentication is configured for this request.".into()
                        })),
                )
                .when_some(self.source_settings.clone(), |el, open| {
                    el.child(
                        Button::new("open-auth-source")
                            .small()
                            .label("Open source settings")
                            .on_click(move |_, window, cx| open(window, cx)),
                    )
                })
                .into_any_element(),
            Mode::None => div().into_any_element(),
            Mode::Bearer => field("Access token", &self.bearer_token, true, cx).into_any_element(),
            Mode::Basic => v_flex()
                .gap_3()
                .child(field("Username", &self.basic_user, false, cx))
                .child(field("Password", &self.basic_pass, true, cx))
                .into_any_element(),
            Mode::ApiKey => v_flex()
                .gap_3()
                .child(field("Key name", &self.api_key_name, false, cx))
                .child(field("Key value", &self.api_key_value, true, cx))
                .child(
                    v_flex().gap_1().child(label("Send API key in", cx)).child(
                        TabBar::new("api-key-placement")
                            .segmented()
                            .small()
                            .menu(true)
                            .selected_index(usize::from(self.api_key_in_query))
                            .child(Tab::new().label("Header"))
                            .child(Tab::new().label("Query parameter"))
                            .on_click(cx.listener(|this, index: &usize, _, cx| {
                                this.api_key_in_query = *index == 1;
                                this.changed(cx);
                            })),
                    ),
                )
                .into_any_element(),
            Mode::OAuth2 => self.render_oauth2(cx),
        };
        v_flex()
            .id("auth-editor")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(620.))
                    .flex_none()
                    .p_3()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Authentication"),
                            )
                            .child(div().flex_1())
                            .child(
                                div().w(px(150.)).child(
                                    Select::new(&self.auth_type)
                                        .small()
                                        .menu_width(px(184.))
                                        .accessibility_label("Authentication type"),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.mode.help()),
                    )
                    .child(div().h(px(1.)).bg(theme.border))
                    .child(content)
                    .when(!matches!(self.mode, Mode::Inherit | Mode::None), |el| {
                        el.child(div().text_xs().text_color(theme.muted_foreground).child(
                            "Use {{variables}} to refer to credentials from your environment.",
                        ))
                    }),
            )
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
