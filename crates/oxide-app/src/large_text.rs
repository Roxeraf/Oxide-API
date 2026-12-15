//! Read-only, virtualized viewer for very large text.
//!
//! The code editor component is designed for documents up to ~50k lines. Large
//! responses (pretty-printed JSON easily reaches millions of lines) are shown
//! here instead: the text is indexed once by line offsets (on a background
//! thread) and only the visible rows are laid out, via GPUI's `uniform_list`.
//! Search runs over the whole text on a background thread; only the matches of
//! visible rows are highlighted.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use oxide_core::text_index::{IndexedText, SearchResult};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::*;

use crate::style::MONO;

/// Lines longer than this are cut for display; the full text stays available
/// for copy and save.
const MAX_DISPLAY_LINE: usize = 2_000;
/// Matches kept for navigation; the count says when there are more.
const MAX_MATCHES: usize = 100_000;

pub struct LargeTextView {
    text: Arc<IndexedText>,
    scroll: UniformListScrollHandle,
    query: Entity<InputState>,
    case_sensitive: bool,
    result: Arc<SearchResult>,
    /// Index into `result.matches`.
    current: Option<usize>,
    /// Bumped for every search; results of older searches are dropped.
    generation: u64,
    searching: bool,
    _subscription: Subscription,
}

impl LargeTextView {
    pub fn new(text: Arc<IndexedText>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find in response"));
        let subscription =
            cx.subscribe_in(
                &query,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.search(true, cx),
                    InputEvent::PressEnter { shift, .. } => this.step(!*shift, cx),
                    _ => {}
                },
            );
        Self {
            text,
            scroll: UniformListScrollHandle::new(),
            query,
            case_sensitive: false,
            result: Arc::new(SearchResult::default()),
            current: None,
            generation: 0,
            searching: false,
            _subscription: subscription,
        }
    }

    /// Starts a search for the current query. `debounce` waits briefly so
    /// typing does not start a full scan per keystroke.
    fn search(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let query = self.query.read(cx).value().to_string();
        if query.is_empty() {
            self.result = Arc::new(SearchResult::default());
            self.current = None;
            self.searching = false;
            cx.notify();
            return;
        }
        self.searching = true;
        cx.notify();
        let text = self.text.clone();
        let case_sensitive = self.case_sensitive;
        cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let stale = this
                    .update(cx, |this, _| this.generation != generation)
                    .unwrap_or(true);
                if stale {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    let started = std::time::Instant::now();
                    let result = text.search(&query, case_sensitive, MAX_MATCHES);
                    // Counts and durations only, never the query or text.
                    tracing::info!(
                        matches = result.matches.len(),
                        truncated = result.truncated,
                        search_ms = started.elapsed().as_secs_f64() * 1e3,
                        "large text search"
                    );
                    result
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.searching = false;
                this.result = Arc::new(result);
                this.current = None;
                this.step(true, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Moves to the next (or previous) match and scrolls it into view.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = self.result.matches.len();
        if n == 0 {
            self.current = None;
            cx.notify();
            return;
        }
        let next = match (self.current, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.current = Some(next);
        self.scroll
            .scroll_to_item(self.result.matches[next].line, ScrollStrategy::Center);
        cx.notify();
    }

    fn status(&self, cx: &App) -> String {
        if self.searching {
            return "Searching…".into();
        }
        let n = self.result.matches.len();
        if self.query.read(cx).value().is_empty() {
            return String::new();
        }
        match (n, self.current) {
            (0, _) => "No matches".into(),
            (_, Some(i)) if self.result.truncated => format!("{}/{}+", i + 1, n),
            (_, Some(i)) => format!("{}/{}", i + 1, n),
            (_, None) => format!("{n}"),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let gutter_w = px(8. * (self.text.line_count().to_string().len() as f32 + 1.));
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hit = HighlightStyle {
            background_color: Some(theme.warning.opacity(0.35)),
            ..Default::default()
        };
        let current_hit = HighlightStyle {
            background_color: Some(theme.warning.opacity(0.8)),
            color: Some(theme.background),
            ..Default::default()
        };
        let matches = &self.result.matches;
        let current = self.current;
        range
            .map(|ix| {
                let line = self.text.line(ix);
                let (shown, cut) = if line.len() > MAX_DISPLAY_LINE {
                    let mut cut = MAX_DISPLAY_LINE;
                    while !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    (
                        format!("{} … (+{} bytes)", &line[..cut], line.len() - cut),
                        cut,
                    )
                } else {
                    (line.to_string(), line.len())
                };
                // Matches on this line (matches are sorted by line).
                let first = matches.partition_point(|m| m.line < ix);
                let highlights: Vec<(Range<usize>, HighlightStyle)> = matches[first..]
                    .iter()
                    .enumerate()
                    .take_while(|(_, m)| m.line == ix)
                    .filter(|(_, m)| m.end <= cut)
                    .map(|(k, m)| {
                        let style = if current == Some(first + k) {
                            current_hit
                        } else {
                            hit
                        };
                        (m.start..m.end, style)
                    })
                    .collect();
                div()
                    .flex()
                    .h(px(20.))
                    .child(
                        div()
                            .w(gutter_w)
                            .flex_none()
                            .text_color(muted)
                            .text_right()
                            .pr_3()
                            .child((ix + 1).to_string()),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .child(StyledText::new(shown).with_highlights(highlights)),
                    )
            })
            .collect()
    }
}

impl Render for LargeTextView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.text.line_count();
        let theme = cx.theme().clone();
        let status = self.status(cx);
        let has_matches = !self.result.matches.is_empty();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().w(px(260.)).child(Input::new(&self.query).xsmall()))
                    .child(
                        Button::new("find-case")
                            .ghost()
                            .xsmall()
                            .label("Aa")
                            .selected(self.case_sensitive)
                            .tooltip("Match case")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.case_sensitive = !this.case_sensitive;
                                this.search(false, cx);
                            })),
                    )
                    .child(
                        Button::new("find-prev")
                            .ghost()
                            .xsmall()
                            .label("↑")
                            .tooltip("Previous match (Shift+Enter)")
                            .disabled(!has_matches)
                            .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
                    )
                    .child(
                        Button::new("find-next")
                            .ghost()
                            .xsmall()
                            .label("↓")
                            .tooltip("Next match (Enter)")
                            .disabled(!has_matches)
                            .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(status),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .font_family(MONO)
                    .text_size(px(13.))
                    .child(
                        uniform_list("large-text", count, cx.processor(Self::render_rows))
                            .track_scroll(&self.scroll)
                            .size_full()
                            .px_2(),
                    ),
            )
    }
}
