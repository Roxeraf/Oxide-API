//! One open request: request bar (method, URL, send), editor and response.

use std::time::Instant;

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    notification::Notification,
    resizable::{h_resizable, resizable_panel, v_resizable},
    select::{Select, SelectEvent, SelectItem, SelectState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::Example;
use oxide_core::{Auth, Method, RequestSpec, Variables};
use oxide_http::CancellationToken;
use oxide_storage::Outcome;

use crate::request_panel::{Edited, RequestPanel, ShowExample};
use crate::response_panel::{PreparedBody, ResponsePanel, SaveAsExample, Target};
use crate::{Services, style};

const CUSTOM: &str = "Custom…";

#[derive(Clone, IntoElement)]
struct MethodChoice(SharedString);

impl RenderOnce for MethodChoice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        style::method_label(&self.0, cx)
    }
}

impl SelectItem for MethodChoice {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        self.0.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(self.clone().into_any_element())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        style::method_label(&self.0, cx)
    }
}

fn method_items() -> Vec<MethodChoice> {
    Method::STANDARD
        .iter()
        .map(Method::as_str)
        .chain([CUSTOM])
        .map(|name| MethodChoice(name.to_owned().into()))
        .collect()
}

/// Where a tab's request is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub collection_id: String,
    pub request_id: String,
}

pub enum TabEvent {
    /// The user asked to send (Enter in the URL field, Send button).
    Submit,
    /// Title, method or dirty state changed.
    Changed,
    /// Keep the current response as a saved example of this request.
    SaveExample(Box<Example>),
    /// A request finished; the spec is what was sent (variables unresolved).
    Finished {
        spec: Box<RequestSpec>,
        outcome: Outcome,
        origin: Option<Origin>,
        environment: Option<String>,
        snapshot: Option<crate::response_compare::Snapshot>,
    },
}

pub struct RequestTab {
    services: Services,
    focus: FocusHandle,
    method: Entity<SelectState<Vec<MethodChoice>>>,
    method_name: SharedString,
    custom_method: Entity<InputState>,
    url: Entity<InputState>,
    request: Entity<RequestPanel>,
    response: Entity<ResponsePanel>,
    inflight: Option<InFlight>,
    validation: Option<SharedString>,
    pub name: SharedString,
    pub origin: Option<Origin>,
    pub dirty: bool,
    pub pinned: bool,
    /// Saved examples of the request (shown in the Examples section).
    examples: Vec<Example>,
    /// The auth `Inherit` resolves to, from the collection or folder.
    inherited_auth: Auth,
    vertical: bool,
    in_comparison: bool,
    _subscriptions: Vec<Subscription>,
}

struct InFlight {
    cancel: CancellationToken,
    _task: Task<()>,
}

impl EventEmitter<TabEvent> for RequestTab {}

impl RequestTab {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let method =
            cx.new(|cx| SelectState::new(method_items(), Some(IndexPath::new(0)), window, cx));
        let custom_method = cx.new(|cx| InputState::new(window, cx).placeholder("METHOD"));
        let url = cx
            .new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/v1/orders"));
        let request = cx.new(|cx| RequestPanel::new(services.clone(), window, cx));
        let response = cx.new(|cx| ResponsePanel::new(window, cx));

        let subscriptions = vec![
            cx.subscribe_in(
                &method,
                window,
                |this, _, ev: &SelectEvent<Vec<MethodChoice>>, window, cx| {
                    let SelectEvent::Confirm(Some(value)) = ev else {
                        return;
                    };
                    if this.method_name != *value {
                        this.method_name = value.clone();
                        this.mark_dirty(cx);
                    }
                    if value.as_ref() == CUSTOM {
                        this.custom_method.update(cx, |s, cx| s.focus(window, cx));
                    }
                    cx.notify();
                },
            ),
            cx.subscribe_in(
                &url,
                window,
                |this, url, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => cx.emit(TabEvent::Submit),
                    InputEvent::Change => {
                        let text = url.read(cx).value().to_string();
                        this.request
                            .update(cx, |r, cx| r.sync_path_vars(&text, window, cx));
                        this.mark_dirty(cx);
                    }
                    _ => {}
                },
            ),
            cx.subscribe(&custom_method, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.mark_dirty(cx);
                }
            }),
            cx.subscribe(&request, |this, _, _: &Edited, cx| this.mark_dirty(cx)),
            cx.subscribe_in(&request, window, |this, _, ev: &ShowExample, window, cx| {
                if let Some(e) = this.examples.get(ev.0).cloned() {
                    this.response
                        .update(cx, |r, cx| r.show_example(&e, window, cx));
                }
            }),
            cx.subscribe(&response, |this, _, ev: &SaveAsExample, cx| {
                let Ok(spec) = this.spec(cx) else { return };
                let mut example = ev.0.clone();
                let mut request = spec;
                oxide_core::secrets::take_secrets(&mut request);
                request.description.clear();
                example.request = Some(request);
                cx.emit(TabEvent::SaveExample(Box::new(example)));
            }),
        ];

        Self {
            services,
            focus: cx.focus_handle(),
            method,
            method_name: "GET".into(),
            custom_method,
            url,
            request,
            response,
            inflight: None,
            validation: None,
            name: "Untitled".into(),
            origin: None,
            dirty: false,
            pinned: false,
            examples: Vec::new(),
            inherited_auth: Auth::None,
            vertical: false,
            in_comparison: false,
            _subscriptions: subscriptions,
        }
    }

    /// Fills the tab from a saved or imported request.
    pub fn load(
        &mut self,
        name: &str,
        spec: &RequestSpec,
        origin: Option<Origin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let standard = Method::STANDARD.contains(&spec.method);
        let label: SharedString = if standard {
            spec.method.as_str().to_string().into()
        } else {
            CUSTOM.into()
        };
        self.method
            .update(cx, |s, cx| s.set_selected_value(&label, window, cx));
        self.method_name = label;
        if !standard {
            let m = spec.method.as_str().to_string();
            self.custom_method
                .update(cx, |s, cx| s.set_value(m, window, cx));
        }
        let url = spec.url.clone();
        self.url.update(cx, |s, cx| s.set_value(url, window, cx));
        self.request.update(cx, |r, cx| r.load(spec, window, cx));
        self.response.update(cx, |r, cx| r.clear_example(cx));
        self.name = name.to_string().into();
        self.origin = origin;
        self.dirty = false;
        self.validation = None;
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    pub fn set_vars(&mut self, vars: crate::auth_editor::VarsFn, cx: &mut Context<Self>) {
        self.request.update(cx, |r, cx| r.set_vars(vars, cx));
    }

    /// Examples and inherited auth of the saved request (from the workspace).
    pub fn set_context(
        &mut self,
        examples: Vec<Example>,
        inherited: Auth,
        inherited_from: Option<String>,
        source_settings: Option<crate::auth_editor::SourceSettings>,
        cx: &mut Context<Self>,
    ) {
        self.examples = examples.clone();
        let hint = inherited_from.map(|source| match &inherited {
            Auth::None | Auth::Inherit => {
                format!("Inherits from {source}, which has no auth: sent without auth.")
            }
            a => format!("Uses {} from {source}.", a.label()),
        });
        self.inherited_auth = inherited;
        self.request.update(cx, |r, cx| {
            r.set_examples(examples, cx);
            r.set_inherit_hint(hint, cx);
            r.set_source_settings(source_settings, cx);
        });
    }

    /// The request as it will be sent: `Inherit` replaced by the collection's or folder's auth.
    pub fn effective_spec(&self, cx: &App) -> Result<RequestSpec, String> {
        let mut spec = self.spec(cx)?;
        spec.auth = spec.auth.or_inherited(&self.inherited_auth);
        Ok(spec)
    }

    pub fn focus_url(tab: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let url = tab.read(cx).url.clone();
        url.update(cx, |s, cx| s.focus(window, cx));
    }

    fn mark_dirty(&mut self, cx: &mut Context<Self>) {
        if !self.dirty {
            self.dirty = true;
            cx.emit(TabEvent::Changed);
            cx.notify();
        }
    }

    pub fn mark_saved(&mut self, name: &str, origin: Origin, cx: &mut Context<Self>) {
        self.name = name.to_string().into();
        self.origin = Some(origin);
        self.dirty = false;
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// The method shown in the tab strip.
    pub fn method_label(&self, cx: &App) -> SharedString {
        if self.method_name.as_ref() == CUSTOM {
            let v = self.custom_method.read(cx).value();
            if v.is_empty() {
                "?".into()
            } else {
                v.to_uppercase().into()
            }
        } else {
            self.method_name.clone()
        }
    }

    pub fn is_running(&self) -> bool {
        self.inflight.is_some()
    }

    /// The request as currently edited, or why it is not valid.
    pub fn spec(&self, cx: &App) -> Result<RequestSpec, String> {
        let method = if self.method_name.as_ref() == CUSTOM {
            Method::parse(&self.custom_method.read(cx).value()).map_err(|e| e.to_string())?
        } else {
            Method::parse(&self.method_name).map_err(|e| e.to_string())?
        };
        let parts = self.request.read(cx).parts(cx)?;
        Ok(RequestSpec {
            method,
            description: parts.description,
            url: self.url.read(cx).value().to_string(),
            path_vars: parts.path_vars,
            query: parts.query,
            headers: parts.headers,
            auth: parts.auth,
            body: parts.body,
            settings: parts.settings,
        })
    }

    pub fn show_validation(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        self.validation = message.map(Into::into);
        cx.notify();
    }

    pub fn snapshot(&self, cx: &App) -> Option<crate::response_compare::Snapshot> {
        self.response.read(cx).snapshot()
    }

    pub fn send(
        &mut self,
        vars: Variables,
        environment: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inflight.is_some() {
            return;
        }
        let spec = match self.spec(cx) {
            Ok(spec) => spec,
            Err(e) => {
                self.show_validation(Some(e), cx);
                return;
            }
        };
        self.validation = None;

        // For the diagnosis view only; resolving here keeps {{base_url}} hosts accurate.
        let target = vars
            .substitute(&spec.url)
            .ok()
            .and_then(|s| oxide_core::resolve::parse_url(&s.text).ok())
            .map(|u| Target {
                host_is_ip: matches!(u.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))),
                https: u.scheme() == "https",
            })
            .unwrap_or_default();

        let cancel = CancellationToken::new();
        let (tx, rx) = futures_channel::oneshot::channel();
        let engine = self.services.engine.clone();
        let tokens = self.services.tokens.clone();
        let token = cancel.clone();
        let sent = spec.clone();
        let mut spec = spec;
        spec.auth = spec.auth.or_inherited(&self.inherited_auth);
        // Everything slow (network, JSON validation, formatting, line indexing)
        // happens on the network runtime; the UI thread only applies results.
        self.services.runtime.spawn(async move {
            let started = Instant::now();
            let result = match engine.send_authorized(&spec, &vars, &tokens, token).await {
                Ok(mut resp) => {
                    let outcome = Outcome::Response {
                        status: resp.status,
                        duration: resp.timing.total,
                        size: resp.body.len() as u64,
                    };
                    let settings = spec.settings;
                    match tokio::task::spawn_blocking(move || {
                        let notes = if resp.body_truncated && !settings.response_schemas.is_empty()
                        {
                            Some(vec![
                                "The response was truncated. Schema checks need the full response."
                                    .into(),
                            ])
                        } else {
                            oxide_core::openapi::validate_response(
                                &settings,
                                resp.status,
                                &resp.body,
                            )
                        };
                        let mut body = PreparedBody::prepare(&mut resp);
                        body.schema_notes = notes;
                        (resp, body)
                    })
                    .await
                    {
                        Ok(done) => (Ok(done), outcome),
                        Err(e) => (
                            Err(oxide_http::HttpError::from_internal(e.to_string())),
                            outcome,
                        ),
                    }
                }
                Err(e) => {
                    let outcome = Outcome::Failed {
                        error: e.title.clone(),
                        duration: started.elapsed(),
                    };
                    (Err(e), outcome)
                }
            };
            let _ = tx.send(result);
        });

        self.response.update(cx, |r, cx| r.start(cx));
        let origin = self.origin.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let (result, outcome) = rx.await.unwrap_or_else(|_| {
                (
                    Err(oxide_http::HttpError::from_internal(
                        "request task ended".into(),
                    )),
                    Outcome::Failed {
                        error: "request task ended".into(),
                        duration: Default::default(),
                    },
                )
            });
            this.update_in(cx, |this, window, cx| {
                this.inflight = None;
                this.response
                    .update(cx, |r, cx| r.finish(result, target, window, cx));
                cx.emit(TabEvent::Finished {
                    spec: Box::new(sent),
                    outcome,
                    origin,
                    environment,
                    snapshot: this.snapshot(cx),
                });
                cx.notify();
            })
            .ok();
        });
        self.inflight = Some(InFlight {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = &self.inflight {
            f.cancel.cancel();
            cx.notify();
        }
    }

    pub fn refresh_variables(&mut self, cx: &mut Context<Self>) {
        self.request
            .update(cx, |panel, cx| panel.refresh_variables(cx));
    }

    fn render_request_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.inflight.is_some();
        let path_count = self.request.read(cx).path_count();
        let theme = cx.theme();
        let url_value = self.url.read(cx).value().to_string();
        let url_field = || Input::new(&self.url).aria_label("Request URL").small();
        let action_row = h_flex()
            .gap_2()
            .min_w_0()
            .when(self.in_comparison, |row| row.gap_1().flex_wrap())
            .child(
                div()
                    .w(if self.in_comparison { px(82.) } else { px(96.) })
                    .flex_none()
                    .child(Select::new(&self.method).accessibility_label("HTTP method").small().menu_width(px(140.))),
            )
            .when(self.method_name.as_ref() == CUSTOM, |el| {
                el.child(
                    div()
                        .w(px(110.))
                        .flex_none()
                        .child(Input::new(&self.custom_method).aria_label("Custom HTTP method").small()),
                )
            })
            .when(!self.in_comparison, |row| row.child(div().flex_1().min_w_0().child(url_field())))
            .when(path_count > 0, |row| row.child(
                Button::new("show-path-variables").small().ghost().label(format!("Path {path_count}"))
                    .tooltip("Open path variables in Params")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.request.update(cx, |panel, cx| panel.open_paths(window, cx));
                    })),
            ))
            .child(
                Button::new("copy-curl")
                    .small()
                    .ghost()
                    .label("cURL")
                    .tooltip("Copy as cURL ({{variables}} are not resolved)")
                    .on_click(cx.listener(|this, _, window, cx| match this.effective_spec(cx) {
                        Ok(spec) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(oxide_core::curl::export(&spec)));
                            window.push_notification(
                                Notification::info("Copied as cURL. {{variables}} are not resolved, so no secrets are copied."),
                                cx,
                            );
                        }
                        Err(e) => this.show_validation(Some(e), cx),
                    })),
            )
            .when(self.in_comparison, |row| row.child(div().flex_1()))
            .child(if running {
                Button::new("cancel")
                    .small()
                    .w(if self.in_comparison { px(64.) } else { px(70.) })
                    .danger()
                    .label("Cancel")
                    .tooltip("Cancel request (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
            } else {
                Button::new("send")
                    .small()
                    .w(if self.in_comparison { px(64.) } else { px(70.) })
                    .primary()
                    .label("Send")
                    .tooltip(if cfg!(target_os = "macos") {
                        "Send (⌘↩)"
                    } else {
                        "Send (Ctrl+Enter)"
                    })
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(TabEvent::Submit)))
            });
        v_flex()
            .gap_1()
            .px_3()
            .py_2()
            .flex_none()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(action_row)
            .when(self.in_comparison, |bar| {
                bar.child(
                    div()
                        .id("comparison-url")
                        .w_full()
                        .min_w_0()
                        .tooltip(move |window, cx| {
                            Tooltip::new(url_value.clone()).build(window, cx)
                        })
                        .child(url_field()),
                )
            })
    }

    pub fn set_layout(&mut self, vertical: bool, in_comparison: bool, cx: &mut Context<Self>) {
        if self.vertical != vertical || self.in_comparison != in_comparison {
            self.vertical = vertical;
            self.in_comparison = in_comparison;
            cx.notify();
        }
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
}

impl Render for RequestTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let split = if self.vertical {
            v_resizable("request-response-stacked")
                .child(
                    resizable_panel()
                        .size(if window.viewport_size().height < px(580.) {
                            px(164.)
                        } else {
                            px(280.)
                        })
                        .size_range(px(112.)..Pixels::MAX)
                        .child(self.request.clone()),
                )
                .child(resizable_panel().child(self.response.clone()))
                .into_any_element()
        } else {
            h_resizable("request-response-side-by-side")
                .child(resizable_panel().size(px(480.)).child(self.request.clone()))
                .child(resizable_panel().child(self.response.clone()))
                .into_any_element()
        };
        let danger = cx.theme().danger;
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(self.render_request_bar(cx))
            .when_some(self.validation.clone(), |el, msg| {
                el.child(div().px_3().py_1().text_sm().text_color(danger).child(msg))
            })
            .child(div().flex_1().min_h_0().child(split))
    }
}
