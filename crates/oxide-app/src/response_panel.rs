//! Response viewer: status line, body (pretty/raw), headers, timing and
//! failure diagnostics.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::Example;
use oxide_core::format::{self, BodyKind};
use oxide_http::{HttpError, HttpResponse, Phase};

use crate::json_tree_view::JsonTreeView;
use crate::large_text::LargeTextView;
use crate::style::{self, MONO};
use oxide_core::json_tree::JsonTree;
use oxide_core::text_index::IndexedText;

/// Above either limit the virtualized viewer is used instead of the editor.
const EDITOR_MAX_BYTES: usize = 2 * 1024 * 1024;
const EDITOR_MAX_LINES: usize = 40_000;

/// Body text prepared off the UI thread.
pub struct PreparedBody {
    pub kind: BodyKind,
    /// Size of the received body in bytes.
    pub size: usize,
    /// Body as text. `None` for binary. Shares memory with the received bytes
    /// when they are valid UTF-8 (the common case).
    pub raw: Option<Arc<str>>,
    /// Exact received bytes, kept only when `raw` is a lossy conversion or
    /// absent, so Save always writes what the server sent.
    original: Option<Arc<Vec<u8>>>,
    /// Formatted body (JSON and XML).
    pub pretty: Option<Arc<str>>,
    /// Why formatting was not possible, e.g. a JSON syntax error.
    pub format_note: Option<String>,
    pub raw_index: Option<Arc<IndexedText>>,
    pub pretty_index: Option<Arc<IndexedText>>,
    pub schema_notes: Option<Vec<String>>,
}

impl PreparedBody {
    /// CPU-heavy: call from a background thread. Takes the body out of `resp`.
    pub fn prepare(resp: &mut HttpResponse) -> Self {
        let body = std::mem::take(&mut resp.body);
        let size = body.len();
        let kind = format::detect_kind(resp.header("content-type"), &body);
        let mut prepared = Self {
            kind,
            size,
            raw: None,
            original: None,
            pretty: None,
            format_note: None,
            raw_index: None,
            pretty_index: None,
            schema_notes: None,
        };
        if kind == BodyKind::Binary {
            prepared.original = Some(Arc::new(body));
            return prepared;
        }
        if kind == BodyKind::Json {
            if resp.body_truncated {
                prepared.format_note = Some("Body was truncated; showing raw text.".into());
            } else {
                match format::validate_json(&body) {
                    Ok(()) => prepared.pretty = Some(format::pretty_json(&body).into()),
                    Err(e) => prepared.format_note = Some(format!("Invalid JSON: {e}")),
                }
            }
        }
        if kind == BodyKind::Xml {
            if resp.body_truncated {
                prepared.format_note = Some("Body was truncated; showing raw text.".into());
            } else {
                match std::str::from_utf8(&body)
                    .map_err(|e| e.to_string())
                    .and_then(format::pretty_xml)
                {
                    Ok(p) => prepared.pretty = Some(p.into()),
                    Err(e) => prepared.format_note = Some(e),
                }
            }
        }
        let raw: Arc<str> = match String::from_utf8(body) {
            Ok(s) => s.into(),
            Err(e) => {
                let lossy = String::from_utf8_lossy(e.as_bytes()).into_owned();
                prepared.original = Some(Arc::new(e.into_bytes()));
                lossy.into()
            }
        };
        let needs_index = |t: &str| {
            t.len() > EDITOR_MAX_BYTES
                || t.bytes().filter(|b| *b == b'\n').count() > EDITOR_MAX_LINES
        };
        prepared.raw_index = needs_index(&raw).then(|| Arc::new(IndexedText::new(raw.clone())));
        prepared.pretty_index = prepared
            .pretty
            .as_ref()
            .filter(|p| needs_index(p))
            .map(|p| Arc::new(IndexedText::new(p.clone())));
        prepared.raw = Some(raw);
        prepared
    }

    /// The exact bytes received.
    fn bytes(&self) -> BodyBytes {
        match (&self.original, &self.raw) {
            (Some(b), _) => BodyBytes::Owned(b.clone()),
            (None, Some(s)) => BodyBytes::Text(s.clone()),
            (None, None) => BodyBytes::Owned(Arc::new(Vec::new())),
        }
    }
}

enum BodyBytes {
    Owned(Arc<Vec<u8>>),
    Text(Arc<str>),
}

impl BodyBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            BodyBytes::Owned(b) => b,
            BodyBytes::Text(s) => s.as_bytes(),
        }
    }
}

/// What the failed request was aimed at, to label phases that never apply.
#[derive(Clone, Copy, Debug, Default)]
pub struct Target {
    pub host_is_ip: bool,
    pub https: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseTab {
    Body,
    Headers,
    Timing,
}

struct Done {
    /// Set when this shows a saved example, not a live response.
    example: Option<SharedString>,
    resp: HttpResponse,
    body: PreparedBody,
    show_pretty: bool,
    tab: ResponseTab,
    large_view: Option<Entity<LargeTextView>>,
    /// The tree view is shown instead of the text.
    show_tree: bool,
    tree: TreeState,
}

/// The JSON tree is built on first use, off the UI thread.
enum TreeState {
    NotBuilt,
    Building,
    Ready(Entity<JsonTreeView>),
    Failed(String),
}

/// Larger documents are not offered as a tree (the index costs ~40 bytes per value).
const TREE_MAX_BYTES: usize = 16 * 1024 * 1024;

enum State {
    Empty,
    Running { started: Instant, _ticker: Task<()> },
    Done(Box<Done>),
    Failed { error: HttpError, target: Target },
}

/// The user wants the shown response kept as a saved example.
pub struct SaveAsExample(pub Example);

pub struct ResponsePanel {
    state: State,
    editor: Entity<EditorState>,
    notice: Option<SharedString>,
}

impl EventEmitter<SaveAsExample> for ResponsePanel {}

impl ResponsePanel {
    pub fn snapshot(&self) -> Option<crate::response_compare::Snapshot> {
        let State::Done(done) = &self.state else {
            return None;
        };
        if done.example.is_some() || done.resp.body_truncated || done.body.size > 256 * 1024 {
            return None;
        }
        Some(crate::response_compare::Snapshot {
            body: done.body.raw.clone()?,
            status: done.resp.status,
            duration: done.resp.timing.total,
        })
    }

    /// Shows a saved example as if it were a response (nothing is sent).
    pub fn show_example(&mut self, e: &Example, window: &mut Window, cx: &mut Context<Self>) {
        let mut resp = HttpResponse {
            status: e.status,
            reason: None,
            version: String::new(),
            headers: e
                .headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            body: e.body.clone().into_bytes(),
            body_truncated: false,
            final_url: url::Url::parse("http://example.invalid/").expect("valid URL"),
            redirects: Vec::new(),
            timing: Default::default(),
            remote_addr: None,
            tls_version: None,
        };
        let body = PreparedBody::prepare(&mut resp);
        let label = if e.status_text.is_empty() {
            e.name.clone()
        } else {
            format!("{} · {}", e.status_text, e.name)
        };
        let mut done = Done {
            example: Some(label.into()),
            resp,
            show_pretty: body.pretty.is_some(),
            body,
            tab: ResponseTab::Body,
            large_view: None,
            show_tree: false,
            tree: TreeState::NotBuilt,
        };
        self.load_body(&mut done, window, cx);
        self.state = State::Done(Box::new(done));
        self.notice = None;
        cx.notify();
    }

    /// Drops a shown example (a different request was loaded).
    pub fn clear_example(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.state, State::Done(d) if d.example.is_some()) {
            self.state = State::Empty;
            cx.notify();
        }
    }

    /// The live response as an example: credentials-bearing headers dropped.
    fn as_example(&self) -> Option<Example> {
        let State::Done(d) = &self.state else {
            return None;
        };
        if d.example.is_some() {
            return None;
        }
        let r = &d.resp;
        let status_text = r.reason.unwrap_or("").to_string();
        Some(Example {
            name: if status_text.is_empty() {
                format!("{}", r.status)
            } else {
                format!("{} {status_text}", r.status)
            },
            status: r.status,
            status_text,
            headers: r
                .headers
                .iter()
                .filter(|(n, _)| !oxide_core::resolve::is_sensitive_header_name(n))
                .map(|(n, v)| oxide_core::KeyValue::new(n.clone(), v.clone()))
                .collect(),
            body: d.body.raw.as_deref().unwrap_or("").to_string(),
            request: None,
        })
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut e = EditorState::new(window, cx)
                .language("json")
                .soft_wrap(false)
                .searchable(true);
            e.set_readonly(true, cx);
            e
        });
        Self {
            state: State::Empty,
            editor,
            notice: None,
        }
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        // Repaint the elapsed-time counter while the request runs.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.state = State::Running {
            started: Instant::now(),
            _ticker: ticker,
        };
        self.notice = None;
        cx.notify();
    }

    pub fn finish(
        &mut self,
        result: Result<(HttpResponse, PreparedBody), HttpError>,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = Instant::now();
        match result {
            Ok((resp, body)) => {
                let show_pretty = body.pretty.is_some();
                let mut done = Done {
                    example: None,
                    resp,
                    body,
                    show_pretty,
                    tab: ResponseTab::Body,
                    large_view: None,
                    show_tree: false,
                    tree: TreeState::NotBuilt,
                };
                self.load_body(&mut done, window, cx);
                self.state = State::Done(Box::new(done));
            }
            Err(error) => self.state = State::Failed { error, target },
        }
        // Only sizes and durations are logged, never content.
        tracing::info!(
            ui_apply_ms = started.elapsed().as_secs_f64() * 1e3,
            "response applied to view"
        );
        window.on_next_frame(move |_, _| {
            tracing::info!(
                first_frame_ms = started.elapsed().as_secs_f64() * 1e3,
                "response rendered"
            );
        });
        cx.notify();
    }

    /// Puts the selected body variant into the editor or the large viewer.
    fn load_body(&mut self, done: &mut Done, window: &mut Window, cx: &mut Context<Self>) {
        let (text, index) = if done.show_pretty {
            (done.body.pretty.clone(), done.body.pretty_index.clone())
        } else {
            (done.body.raw.clone(), done.body.raw_index.clone())
        };
        done.large_view = None;
        match (text, index) {
            (_, Some(index)) => {
                done.large_view = Some(cx.new(|cx| LargeTextView::new(index, window, cx)));
                self.editor.update(cx, |e, cx| e.set_value("", window, cx));
            }
            (Some(text), None) => {
                let lang = done.body.kind.language();
                self.editor.update(cx, |e, cx| {
                    e.set_highlighter(lang, cx);
                    e.set_value(text.to_string(), window, cx);
                });
            }
            (None, None) => self.editor.update(cx, |e, cx| e.set_value("", window, cx)),
        }
    }

    /// Switches to the tree view, building the tree index on first use.
    fn show_tree(&mut self, cx: &mut Context<Self>) {
        let State::Done(d) = &mut self.state else {
            return;
        };
        if d.body.kind != BodyKind::Json || d.body.pretty.is_none() || d.body.size > TREE_MAX_BYTES
        {
            return;
        }
        d.show_tree = true;
        if matches!(d.tree, TreeState::NotBuilt) {
            d.tree = TreeState::Building;
            let Some(raw) = d.body.raw.clone() else {
                return;
            };
            let task = cx.background_spawn(async move {
                let started = Instant::now();
                let tree = JsonTree::parse(raw);
                if let Ok(t) = &tree {
                    tracing::info!(
                        nodes = t.len(),
                        build_ms = started.elapsed().as_secs_f64() * 1e3,
                        "json tree built"
                    );
                }
                tree
            });
            cx.spawn(async move |this, cx| {
                let tree = task.await;
                this.update(cx, |this, cx| {
                    if let State::Done(d) = &mut this.state {
                        d.tree = match tree {
                            Ok(t) => TreeState::Ready(cx.new(|_| JsonTreeView::new(Arc::new(t)))),
                            Err(e) => TreeState::Failed(e),
                        };
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn current_text(&self) -> Option<Arc<str>> {
        match &self.state {
            State::Done(d) if d.show_pretty => d.body.pretty.clone(),
            State::Done(d) => d.body.raw.clone(),
            _ => None,
        }
    }

    fn copy_body(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.current_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(t.to_string()));
            self.notice = Some("Copied to clipboard".into());
            cx.notify();
        }
    }

    fn save_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Done(done) = &self.state else {
            return;
        };
        // Save the exact bytes received, not the formatted view.
        let bytes = done.body.bytes();
        let ext = match done.body.kind {
            BodyKind::Json => "json",
            BodyKind::Xml => "xml",
            BodyKind::Html => "html",
            BodyKind::Text => "txt",
            _ => "bin",
        };
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&dir, Some(&format!("response.{ext}")));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let result = cx
                .background_executor()
                .spawn(async move { std::fs::write(&path, bytes.as_slice()).map(|_| path) })
                .await;
            this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(p) => format!("Saved to {}", p.display()).into(),
                    Err(e) => format!("Save failed: {e}").into(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_status_line(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let row = h_flex()
            .h(px(34.))
            .px_3()
            .gap_3()
            .text_sm()
            .border_b_1()
            .border_color(theme.border);
        match &self.state {
            State::Empty => row
                .text_color(muted)
                .child("No response yet")
                .into_any_element(),
            State::Running { started, .. } => row
                .text_color(muted)
                .child(format!(
                    "Sending… {}",
                    format::human_duration(started.elapsed())
                ))
                .into_any_element(),
            State::Failed { error, .. } if error.kind == oxide_http::FailureKind::Cancelled => {
                row.text_color(muted).child("Cancelled").into_any_element()
            }
            State::Failed { error, .. } => row
                .child(
                    div()
                        .text_color(style::failure(cx))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(error.title.clone()),
                )
                .child(
                    div()
                        .text_color(muted)
                        .child(format!("during {}", error.phase.label())),
                )
                .into_any_element(),
            State::Done(d) if d.example.is_some() => {
                let r = &d.resp;
                row.child(
                    div()
                        .px_1p5()
                        .rounded_sm()
                        .text_xs()
                        .bg(theme.secondary)
                        .child("Saved example"),
                )
                .child(
                    div()
                        .text_color(style::status_color(r.status, cx))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(if r.status == 0 {
                            "—".to_string()
                        } else {
                            r.status.to_string()
                        }),
                )
                .child(
                    div()
                        .text_color(muted)
                        .child(d.example.clone().unwrap_or_default()),
                )
                .child(div().flex_1())
                .child(
                    Button::new("copy-body")
                        .ghost()
                        .xsmall()
                        .label("Copy")
                        .disabled(d.body.raw.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.copy_body(cx))),
                )
                .into_any_element()
            }
            State::Done(d) => {
                let r = &d.resp;
                let mut size = format::human_size(d.body.size as u64);
                if r.body_truncated {
                    size.push_str(" (truncated)");
                }
                let content_type = r
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                    .and_then(|(_, value)| value.split(';').next())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                let response = cx.weak_entity();
                row.child(
                    div()
                        .flex_none()
                        .text_color(style::status_color(r.status, cx))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{} {}", r.status, r.reason.unwrap_or(""))),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_2()
                        .text_color(muted)
                        .child(
                            div()
                                .flex_none()
                                .child(format::human_duration(r.timing.total)),
                        )
                        .child(div().flex_none().child(size))
                        .when(!r.redirects.is_empty(), |el| {
                            el.child(div().flex_none().child(format!(
                                "{} redirect{}",
                                r.redirects.len(),
                                if r.redirects.len() == 1 { "" } else { "s" }
                            )))
                        })
                        .when_some(content_type, |el, mime| {
                            el.child(div().min_w_0().truncate().child(mime))
                        }),
                )
                .when_some(self.notice.clone(), |el, notice| {
                    el.child(
                        div()
                            .max_w(px(86.))
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(notice),
                    )
                })
                .child(
                    Button::new("copy-body")
                        .ghost()
                        .xsmall()
                        .label("Copy")
                        .disabled(d.body.raw.is_none())
                        .on_click(cx.listener(|this, _, _, cx| this.copy_body(cx))),
                )
                .child(
                    Button::new("response-actions")
                        .ghost()
                        .small()
                        .icon(IconName::Ellipsis)
                        .accessibility_label("Response actions")
                        .tooltip("Response actions")
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            let save = response.clone();
                            let example = response.clone();
                            menu.item(PopupMenuItem::new("Save response…").on_click(
                                move |_, window, cx| {
                                    save.update(cx, |this, cx| this.save_body(window, cx)).ok();
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Save as example").on_click(move |_, _, cx| {
                                    example
                                        .update(cx, |this, cx| {
                                            if let Some(example) = this.as_example() {
                                                cx.emit(SaveAsExample(example));
                                            }
                                        })
                                        .ok();
                                }),
                            )
                        }),
                )
                .into_any_element()
            }
        }
    }

    fn render_done(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let State::Done(d) = &self.state else {
            unreachable!()
        };
        let tab_ix = d.tab as usize;
        let is_example = d.example.is_some();
        let header_count = d.resp.headers.len();
        let has_pretty = d.body.pretty.is_some();
        let show_pretty = d.show_pretty;
        let show_tree = d.show_tree;
        let tree_possible = d.body.kind == BodyKind::Json && has_pretty;
        let tree_allowed = tree_possible && d.body.size <= TREE_MAX_BYTES;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        let tabs = h_flex()
            .px_2()
            .h(px(32.))
            .border_b_1()
            .border_color(border)
            .child(
                TabBar::new("response-tabs")
                    .flex_1()
                    .min_w_0()
                    .menu(true)
                    .underline()
                    .xsmall()
                    .selected_index(tab_ix)
                    .child(Tab::new().label("Body"))
                    .child(Tab::new().label(format!("Headers {header_count}")))
                    .when(!is_example, |bar| bar.child(Tab::new().label("Timing")))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        if let State::Done(d) = &mut this.state {
                            d.tab = match ix {
                                0 => ResponseTab::Body,
                                1 => ResponseTab::Headers,
                                _ => ResponseTab::Timing,
                            };
                            cx.notify();
                        }
                    })),
            )
            .when(d.tab == ResponseTab::Body && d.body.raw.is_some(), |el| {
                el.child(
                    TabBar::new("body-mode")
                        .flex_none()
                        .segmented()
                        .xsmall()
                        .selected_index(match (show_tree, show_pretty) {
                            (true, _) => 2,
                            (false, true) => 0,
                            (false, false) => 1,
                        })
                        .child(Tab::new().label("Pretty").disabled(!has_pretty))
                        .child(Tab::new().label("Raw"))
                        .when(tree_possible, |bar| {
                            bar.child(Tab::new().label("Tree").disabled(!tree_allowed))
                        })
                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                            if *ix == 2 {
                                this.show_tree(cx);
                                return;
                            }
                            let pretty = *ix == 0;
                            let mut state = std::mem::replace(&mut this.state, State::Empty);
                            if let State::Done(d) = &mut state {
                                d.show_tree = false;
                                if d.show_pretty != pretty && (!pretty || d.body.pretty.is_some()) {
                                    d.show_pretty = pretty;
                                    this.load_body(d, window, cx);
                                }
                            }
                            this.state = state;
                            cx.notify();
                        })),
                )
            });

        let content: AnyElement = match d.tab {
            ResponseTab::Body => {
                let note = d.body.format_note.clone();
                let body: AnyElement = if d.body.raw.is_none() {
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(muted)
                        .child(format!(
                            "Binary content ({}). Use Save… to write it to a file.",
                            d.resp.header("content-type").unwrap_or("unknown type")
                        ))
                        .into_any_element()
                } else if d.body.kind == BodyKind::Empty {
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(muted)
                        .child("Empty body")
                        .into_any_element()
                } else if d.show_tree {
                    match &d.tree {
                        TreeState::Ready(view) => view.clone().into_any_element(),
                        TreeState::Failed(e) => div()
                            .p_4()
                            .text_sm()
                            .text_color(muted)
                            .child(format!("The tree could not be built: {e}"))
                            .into_any_element(),
                        _ => div()
                            .p_4()
                            .text_sm()
                            .text_color(muted)
                            .child("Building tree…")
                            .into_any_element(),
                    }
                } else if let Some(large) = &d.large_view {
                    large.clone().into_any_element()
                } else {
                    Editor::new(&self.editor).h_full().into_any_element()
                };
                v_flex()
                    .size_full()
                    .when_some(note, |el, n| {
                        el.child(div().px_3().py_1().text_xs().text_color(muted).child(n))
                    })
                    .when(d.large_view.is_some() && !d.show_tree, |el| {
                        let text = if d.body.kind == BodyKind::Json {
                            "Large response: fast read-only viewer without highlighting. Tree view up to 16 MB."
                        } else {
                            "Large response: fast read-only viewer without highlighting."
                        };
                        el.child(div().px_3().py_1().text_xs().text_color(muted).child(text))
                    })
                    .child(div().flex_1().min_h_0().child(body))
                    .into_any_element()
            }
            ResponseTab::Headers => render_kv_table(
                d.resp
                    .headers
                    .iter()
                    .map(|(n, v)| (n.clone(), v.clone()))
                    .collect(),
                cx,
            ),
            ResponseTab::Timing => render_timing(&d.resp, cx),
        };

        v_flex()
            .size_full()
            .child(tabs)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }
}

fn render_kv_table(rows: Vec<(String, String)>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .id("kv-table")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .font_family(MONO)
        .text_size(px(12.5))
        .children(rows.into_iter().map(|(n, v)| {
            h_flex()
                .items_start()
                .py(px(3.))
                .border_b_1()
                .border_color(theme.border.opacity(0.5))
                .child(
                    div()
                        .w(px(220.))
                        .flex_none()
                        .text_color(theme.muted_foreground)
                        .child(n),
                )
                .child(div().flex_1().child(v))
        }))
        .into_any_element()
}

fn timing_row(label: &str, value: impl Into<SharedString>, ok: Option<bool>, cx: &App) -> Div {
    let theme = cx.theme();
    let (mark, color) = match ok {
        Some(true) => ("✓", style::success(cx)),
        Some(false) => ("✗", style::failure(cx)),
        None => ("–", theme.muted_foreground),
    };
    h_flex()
        .gap_2()
        .py(px(3.))
        .child(div().w(px(14.)).text_color(color).child(mark))
        .child(
            div()
                .w(px(240.))
                .text_color(theme.muted_foreground)
                .child(label.to_string()),
        )
        .child(div().child(value.into()))
}

fn render_timing(r: &HttpResponse, cx: &App) -> AnyElement {
    let t = &r.timing;
    let d = format::human_duration;
    let https = r.final_url.scheme() == "https";
    let dns = match (t.dns, t.connection_reused, r.final_url.host()) {
        (Some(v), _, _) => d(v),
        (None, true, _) => "reused connection".into(),
        (None, false, Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))) => {
            "skipped (IP address)".into()
        }
        (None, false, _) => "not measured".into(),
    };
    let connect = match t.connect {
        Some(v) => format!(
            "{}{}",
            d(v),
            if https {
                " (includes TLS handshake)"
            } else {
                ""
            }
        ),
        None if t.connection_reused => "reused connection".into(),
        None => "not measured".into(),
    };
    let tls = if !https {
        "skipped (HTTP)".into()
    } else if t.connection_reused {
        "reused connection".into()
    } else {
        r.tls_version
            .clone()
            .unwrap_or_else(|| "used (version not reported)".into())
    };
    let muted = cx.theme().muted_foreground;
    v_flex()
        .id("timing")
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .text_sm()
        .child(div().text_xs().text_color(muted).pb_2().child(
            "Phases of the final request. Connection setup and TLS handshake are measured together.",
        ))
        .child(timing_row("DNS resolution", dns, t.dns.map(|_| true), cx))
        .child(timing_row("Connection setup", connect, t.connect.map(|_| true), cx))
        .child(timing_row("TLS", tls, (https && !t.connection_reused && r.tls_version.is_some()).then_some(true), cx))
        .child(timing_row("Request sent → headers received", d(t.time_to_headers), Some(true), cx))
        .child(timing_row("Body download", d(t.download), Some(true), cx))
        .child(timing_row("Total (incl. redirects)", d(t.total), None, cx))
        .child(div().h(px(12.)))
        .child(timing_row("HTTP version", r.version.clone(), None, cx))
        .child(timing_row(
            "Remote address",
            r.remote_addr.map(|a| a.to_string()).unwrap_or_else(|| "not reported".into()),
            None,
            cx,
        ))
        .child(timing_row("Final URL", r.final_url.to_string(), None, cx))
        .when(!r.redirects.is_empty(), |el| {
            el.child(div().pt_3().pb_1().font_weight(FontWeight::SEMIBOLD).child("Redirect chain"))
                .children(r.redirects.iter().map(|h| {
                    div()
                        .font_family(MONO)
                        .text_xs()
                        .py(px(2.))
                        .child(format!("{} {} {} → {}", h.status, h.method, h.from, h.location))
                }))
        })
        .into_any_element()
}

const PIPELINE: [Phase; 6] = [
    Phase::UrlValidation,
    Phase::Dns,
    Phase::Connect,
    Phase::Tls,
    Phase::Response,
    Phase::Body,
];

fn render_failure(error: &HttpError, target: Target, cx: &App) -> AnyElement {
    let Target { host_is_ip, https } = target;
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let failed_at = match error.phase {
        Phase::Send => Phase::Response,
        p => p,
    };
    // Token and file failures happen before the request's own network phases.
    let pipeline: Vec<Phase> = if matches!(error.phase, Phase::Auth | Phase::Prepare) {
        let mut p = vec![Phase::UrlValidation, error.phase];
        p.extend_from_slice(&PIPELINE[1..]);
        p
    } else {
        PIPELINE.to_vec()
    };
    let failed_ix = pipeline.iter().position(|p| *p == failed_at).unwrap_or(0);
    let cancelled = matches!(error.kind, oxide_http::FailureKind::Cancelled);
    // Through a proxy the target host is resolved by the proxy, so nothing
    // about DNS for the target is known here.
    let proxied = matches!(error.kind, oxide_http::FailureKind::Proxy);

    let steps = pipeline.iter().enumerate().map(|(ix, phase)| {
        let (value, ok): (String, Option<bool>) = if cancelled {
            ("—".into(), None)
        } else if *phase == Phase::Dns && proxied {
            ("done by the proxy (not observed)".into(), None)
        } else if *phase == Phase::Dns && host_is_ip {
            ("not needed (IP address)".into(), None)
        } else if *phase == Phase::Tls && !https {
            ("not used (http)".into(), None)
        } else if ix < failed_ix {
            let measured = match phase {
                Phase::Dns => error.dns,
                Phase::Connect => error.connect,
                _ => None,
            };
            match measured {
                Some(d) => (
                    format!("passed ({})", format::human_duration(d)),
                    Some(true),
                ),
                None => ("passed".into(), Some(true)),
            }
        } else if ix == failed_ix {
            (format!("failed: {}", error.title), Some(false))
        } else {
            ("not reached".into(), None)
        };
        timing_row(phase.label(), value, ok, cx)
    });

    v_flex()
        .id("failure")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .gap_3()
        .text_sm()
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(error.title.clone()),
                )
                .child(div().child(error.explanation.clone())),
        )
        .when(!error.hints.is_empty(), |el| {
            el.child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("WHAT TO CHECK"))
                    .children(error.hints.iter().map(|h| div().child(format!("• {h}")))),
            )
        })
        .when(!cancelled, |el| {
            el.child(
                v_flex()
                    .gap_0()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .pb_1()
                            .child("WHERE IT FAILED"),
                    )
                    .children(steps),
            )
        })
        .when(!error.chain.is_empty(), |el| {
            el.child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("TECHNICAL DETAILS"))
                    .child(
                        div()
                            .p_2()
                            .rounded(px(4.))
                            .bg(theme.muted)
                            .font_family(MONO)
                            .text_xs()
                            .children(error.chain.iter().map(|c| div().child(c.clone()))),
                    ),
            )
        })
        .into_any_element()
}

impl Render for ResponsePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.render_status_line(cx);
        let muted = cx.theme().muted_foreground;
        let body: AnyElement = match &self.state {
            State::Empty => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1()
                .text_sm()
                .text_color(muted)
                .child("Enter a URL and press Send")
                .child(div().text_xs().child(if cfg!(target_os = "macos") {
                    "⌘↩ send · Esc cancel · ⌘L focus URL · ⌘F search response"
                } else {
                    "Ctrl+Enter send · Esc cancel · Ctrl+L focus URL · Ctrl+F search response"
                }))
                .into_any_element(),
            State::Running { .. } => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted)
                .child("Waiting for response… (Esc to cancel)")
                .into_any_element(),
            State::Failed { error, target } => render_failure(error, *target, cx),
            State::Done(_) => self.render_done(cx),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(status)
            .when_some(
                match &self.state {
                    State::Done(done) => done.body.schema_notes.as_ref(),
                    _ => None,
                },
                |element, notes| {
                    let theme = cx.theme().clone();
                    element.child(
                        v_flex()
                            .px_3()
                            .py_2()
                            .max_h(px(100.))
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if notes.is_empty() {
                                        theme.success
                                    } else {
                                        theme.warning
                                    })
                                    .child(if notes.is_empty() {
                                        "OpenAPI response shape matches".to_owned()
                                    } else {
                                        format!("Schema checks · {} issue(s)", notes.len())
                                    }),
                            )
                            .children(notes.iter().take(3).map(|note| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(note.clone())
                            })),
                    )
                },
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}
