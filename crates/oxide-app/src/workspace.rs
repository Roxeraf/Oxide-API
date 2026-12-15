//! The main window: request bar, request editor and response viewer.

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    resizable::{h_resizable, resizable_panel, v_resizable},
    select::{Select, SelectEvent, SelectState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::{Method, RequestSpec, Variables};
use oxide_http::CancellationToken;

use crate::request_panel::RequestPanel;
use crate::response_panel::{PreparedBody, ResponsePanel, Target};
use crate::{CancelRequest, FocusUrl, SendRequest, Services, ToggleTheme, style};

const CUSTOM: &str = "Custom…";

fn method_items() -> Vec<SharedString> {
    Method::STANDARD
        .iter()
        .map(|m| SharedString::from(m.as_str().to_string()))
        .chain([SharedString::from(CUSTOM)])
        .collect()
}

pub struct Workspace {
    services: Services,
    focus: FocusHandle,
    method: Entity<SelectState<Vec<SharedString>>>,
    method_name: SharedString,
    custom_method: Entity<InputState>,
    url: Entity<InputState>,
    request: Entity<RequestPanel>,
    response: Entity<ResponsePanel>,
    inflight: Option<InFlight>,
    validation: Option<SharedString>,
    vertical: bool,
    _subscriptions: Vec<Subscription>,
}

struct InFlight {
    cancel: CancellationToken,
    _task: Task<()>,
}

impl Workspace {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let method =
            cx.new(|cx| SelectState::new(method_items(), Some(IndexPath::new(0)), window, cx));
        let custom_method = cx.new(|cx| InputState::new(window, cx).placeholder("METHOD"));
        let url = cx
            .new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/v1/orders"));
        let request = cx.new(|cx| RequestPanel::new(window, cx));
        let response = cx.new(|cx| ResponsePanel::new(window, cx));

        let subscriptions = vec![
            cx.subscribe_in(
                &method,
                window,
                |this, _, ev: &SelectEvent<Vec<SharedString>>, window, cx| {
                    let SelectEvent::Confirm(Some(value)) = ev else {
                        return;
                    };
                    this.method_name = value.clone();
                    if value.as_ref() == CUSTOM {
                        this.custom_method.update(cx, |s, cx| s.focus(window, cx));
                    }
                    cx.notify();
                },
            ),
            cx.subscribe_in(&url, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.send(window, cx);
                }
            }),
        ];

        url.update(cx, |s, cx| s.focus(window, cx));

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
            vertical: false,
            _subscriptions: subscriptions,
        }
    }

    fn build_spec(&self, cx: &App) -> Result<RequestSpec, String> {
        let method = if self.method_name.as_ref() == CUSTOM {
            Method::parse(&self.custom_method.read(cx).value()).map_err(|e| e.to_string())?
        } else {
            Method::parse(&self.method_name).map_err(|e| e.to_string())?
        };
        let parts = self.request.read(cx).parts(cx)?;
        Ok(RequestSpec {
            method,
            url: self.url.read(cx).value().to_string(),
            query: Vec::new(),
            headers: parts.headers,
            auth: parts.auth,
            body: parts.body,
            settings: parts.settings,
        })
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inflight.is_some() {
            return;
        }
        let spec = match self.build_spec(cx) {
            Ok(spec) => spec,
            Err(e) => {
                self.validation = Some(e.into());
                cx.notify();
                return;
            }
        };
        self.validation = None;

        let target = oxide_core::resolve::parse_url(&spec.url)
            .map(|u| Target {
                host_is_ip: matches!(u.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))),
                https: u.scheme() == "https",
            })
            .unwrap_or_default();

        let cancel = CancellationToken::new();
        let (tx, rx) = futures_channel::oneshot::channel();
        let engine = self.services.engine.clone();
        let token = cancel.clone();
        // Everything slow (network, JSON validation, formatting, line indexing)
        // happens on the network runtime; the UI thread only applies results.
        self.services.runtime.spawn(async move {
            let vars = Variables::new();
            let result = match engine.send(&spec, &vars, token).await {
                Ok(mut resp) => match tokio::task::spawn_blocking(move || {
                    let body = PreparedBody::prepare(&mut resp);
                    (resp, body)
                })
                .await
                {
                    Ok(done) => Ok(done),
                    Err(e) => Err(oxide_http::HttpError::from_internal(e.to_string())),
                },
                Err(e) => Err(e),
            };
            let _ = tx.send(result);
        });

        self.response.update(cx, |r, cx| r.start(cx));
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = rx.await.unwrap_or_else(|_| {
                Err(oxide_http::HttpError::from_internal(
                    "request task ended".into(),
                ))
            });
            this.update_in(cx, |this, window, cx| {
                this.inflight = None;
                this.response
                    .update(cx, |r, cx| r.finish(result, target, window, cx));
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

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = &self.inflight {
            f.cancel.cancel();
            cx.notify();
        }
    }

    fn render_request_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.inflight.is_some();
        let theme = cx.theme();
        let method_color = style::method_color(&self.method_name, cx);
        h_flex()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .w(px(112.))
                    .flex_none()
                    .text_color(method_color)
                    .child(Select::new(&self.method).small().menu_width(px(140.))),
            )
            .when(self.method_name.as_ref() == CUSTOM, |el| {
                el.child(
                    div()
                        .w(px(110.))
                        .flex_none()
                        .child(Input::new(&self.custom_method).small()),
                )
            })
            .child(div().flex_1().child(Input::new(&self.url).small()))
            .child(if running {
                Button::new("cancel")
                    .small()
                    .danger()
                    .label("Cancel")
                    .tooltip("Cancel request (Esc)")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
            } else {
                Button::new("send")
                    .small()
                    .primary()
                    .label("Send")
                    .tooltip(if cfg!(target_os = "macos") {
                        "Send (⌘↩)"
                    } else {
                        "Send (Ctrl+Enter)"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
            })
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(32.))
            .px_3()
            .gap_3()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("Oxide API"),
            )
            .child("No environment")
            .child(div().flex_1())
            .child(
                Button::new("layout")
                    .ghost()
                    .xsmall()
                    .label(if self.vertical {
                        "Side by side"
                    } else {
                        "Stacked"
                    })
                    .tooltip("Toggle request/response layout")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.vertical = !this.vertical;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("theme")
                    .ghost()
                    .xsmall()
                    .label(if theme.is_dark() { "Light" } else { "Dark" })
                    .tooltip("Toggle light/dark theme")
                    .on_click(cx.listener(|_, _, window, cx| style::toggle_theme(window, cx))),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let split = if self.vertical {
            v_resizable("main-split")
                .child(resizable_panel().size(px(300.)).child(self.request.clone()))
                .child(resizable_panel().child(self.response.clone()))
                .into_any_element()
        } else {
            h_resizable("main-split")
                .child(resizable_panel().size(px(520.)).child(self.request.clone()))
                .child(resizable_panel().child(self.response.clone()))
                .into_any_element()
        };
        let danger = cx.theme().danger;
        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SendRequest, window, cx| this.send(window, cx)))
            .on_action(cx.listener(|this, _: &CancelRequest, _, cx| this.cancel(cx)))
            .on_action(cx.listener(|this, _: &FocusUrl, window, cx| {
                this.url.update(cx, |s, cx| s.focus(window, cx));
            }))
            .on_action(
                cx.listener(|_, _: &ToggleTheme, window, cx| style::toggle_theme(window, cx)),
            )
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_toolbar(cx))
            .child(self.render_request_bar(cx))
            .when_some(self.validation.clone(), |el, msg| {
                el.child(div().px_3().py_1().text_sm().text_color(danger).child(msg))
            })
            .child(div().flex_1().min_h_0().child(split))
    }
}
