//! Command palette: one search field over open tabs, saved requests, recent
//! history, environments and commands.
//!
//! The palette takes a snapshot of the workspace when it opens and searches
//! that in memory on every keystroke (no disk I/O), so it stays fast with
//! large collections. Ranking is our own (see [`fuzzy`]); gpui-kit's
//! `Command` only renders the list and handles keyboard navigation.

use std::ops::Range;

use gpui_kit::component::{
    ActiveTheme as _, IndexPath, Sizable as _, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
    h_flex,
    kbd::Kbd,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use oxide_core::collection::Item;
use oxide_storage::Outcome;

use crate::request_tab::Origin;
use crate::style;
use crate::workspace::Workspace;

/// What the palette searches when it opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Everything. A leading `>` narrows to commands.
    All,
    /// Commands only (opens with `>` in the field).
    Commands,
    /// Environments only.
    Environments,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub(crate) enum Group {
    Tabs,
    Requests,
    History,
    Environments,
    Commands,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Group::Tabs => "Open tabs",
            Group::Requests => "Requests",
            Group::History => "Recent",
            Group::Environments => "Environments",
            Group::Commands => "Commands",
        }
    }

    /// How many results a group shows: without a query, with one.
    fn limits(self) -> (usize, usize) {
        match self {
            Group::Tabs => (20, 10),
            Group::Requests => (0, 50),
            Group::History => (5, 8),
            Group::Environments => (0, 10),
            Group::Commands => (8, 20),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Target {
    Tab(usize),
    Request(Origin),
    History(i64),
    /// `None` is "No environment".
    Environment(Option<String>),
    Command(fn() -> Box<dyn Action>),
}

/// One searchable row, with its search fields lowercased once up front.
pub(crate) struct Entry {
    pub(crate) group: Group,
    pub(crate) title: SharedString,
    pub(crate) method: Option<SharedString>,
    /// Muted text after the title (URL, variable count).
    pub(crate) detail: SharedString,
    /// Right-aligned text (collection path, status · age, unsaved mark).
    pub(crate) trailing: Option<(SharedString, Option<u16>)>,
    pub(crate) checked: bool,
    pub(crate) target: Target,
    title_lc: Vec<char>,
    detail_lc: Vec<char>,
    /// Keywords, collection path and method, space separated.
    extra_lc: Vec<char>,
}

impl Entry {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        group: Group,
        title: impl Into<SharedString>,
        method: Option<SharedString>,
        detail: impl Into<SharedString>,
        extra: &str,
        trailing: Option<(SharedString, Option<u16>)>,
        checked: bool,
        target: Target,
    ) -> Self {
        let title = title.into();
        let detail = detail.into();
        let extra = match &method {
            Some(m) => format!("{extra} {m}"),
            None => extra.to_string(),
        };
        Self {
            group,
            title_lc: lower(&title),
            detail_lc: lower(&detail),
            extra_lc: lower(&extra),
            title,
            method,
            detail,
            trailing,
            checked,
            target,
        }
    }
}

fn lower(s: &str) -> Vec<char> {
    s.chars().map(lower_char).collect()
}

/// Lowercases one char to one char, so indices stay aligned with the text.
fn lower_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_word_start(hay: &[char], i: usize) -> bool {
    i == 0 || !hay[i - 1].is_alphanumeric()
}

/// Finds `needle` as a substring of `hay` (both lowercased) and scores it.
fn substring(needle: &[char], hay: &[char]) -> Option<(i32, usize)> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    let mut best: Option<(i32, usize)> = None;
    for start in 0..=hay.len() - needle.len() {
        if hay[start..start + needle.len()] == *needle {
            let mut score = 100 + 4 * needle.len() as i32;
            if start == 0 {
                score += 40;
            } else if is_word_start(hay, start) {
                score += 25;
            }
            if needle.len() == hay.len() {
                score += 30;
            }
            score -= (start as i32).min(20);
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, start));
            }
        }
    }
    best
}

/// Scores `needle` against `hay` (both lowercased): a substring match first,
/// otherwise an in-order subsequence (`nwrq` finds "new request"). Returns the
/// score and the matched char positions in `hay`.
pub(crate) fn fuzzy(needle: &[char], hay: &[char]) -> Option<(i32, Vec<usize>)> {
    if let Some((score, start)) = substring(needle, hay) {
        return Some((score, (start..start + needle.len()).collect()));
    }
    // Two greedy passes: first occurrence, and word starts first ("aeo" in
    // api.example.com/orders). The better one wins.
    let plain = subsequence(needle, hay, false);
    let starts = subsequence(needle, hay, true);
    let best = match (plain, starts) {
        (Some(a), Some(b)) => Some(if b.0 > a.0 { b } else { a }),
        (a, b) => a.or(b),
    }?;
    // A scattered subsequence is noise; demand some structure.
    (best.0 >= 18 * needle.len() as i32).then_some(best)
}

fn subsequence(needle: &[char], hay: &[char], prefer_starts: bool) -> Option<(i32, Vec<usize>)> {
    let mut positions = Vec::with_capacity(needle.len());
    let mut score = 0;
    let mut from = 0;
    let mut last: Option<usize> = None;
    for &c in needle {
        let mut candidates = (from..hay.len()).filter(|&i| hay[i] == c);
        let first = candidates.next()?;
        let i = if prefer_starts && !is_word_start(hay, first) {
            (first..hay.len())
                .find(|&i| hay[i] == c && is_word_start(hay, i))
                .unwrap_or(first)
        } else {
            first
        };
        score += 10;
        if is_word_start(hay, i) {
            score += 20;
        }
        match last {
            Some(l) if l + 1 == i => score += 15,
            Some(l) => score -= ((i - l - 1) as i32).min(8),
            None => score -= (i as i32).min(10),
        }
        positions.push(i);
        last = Some(i);
        from = i + 1;
    }
    Some((score, positions))
}

/// Scores an entry for whitespace-separated query tokens. Every token must
/// match somewhere; title matches weigh most. Returns the score and the
/// matched char positions in the title.
pub(crate) fn score_entry(e: &Entry, tokens: &[Vec<char>]) -> Option<(i32, Vec<usize>)> {
    let mut total = 0;
    let mut marks = Vec::new();
    for t in tokens {
        let title = fuzzy(t, &e.title_lc).map(|(s, p)| (s * 2, Some(p)));
        let other = substring(t, &e.detail_lc)
            .into_iter()
            .chain(substring(t, &e.extra_lc))
            .map(|(s, _)| (s, None))
            .max_by_key(|(s, _)| *s);
        let (s, p) = match (title, other) {
            (Some(a), Some(b)) => {
                if a.0 >= b.0 {
                    a
                } else {
                    b
                }
            }
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
        };
        total += s;
        if let Some(p) = p {
            marks.extend(p);
        }
    }
    marks.sort_unstable();
    marks.dedup();
    Some((total, marks))
}

/// Byte ranges of the given char positions, merged where adjacent.
fn char_ranges(text: &str, positions: &[usize]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut want = positions.iter().peekable();
    for (ci, (bi, c)) in text.char_indices().enumerate() {
        if want.peek() != Some(&&ci) {
            continue;
        }
        want.next();
        let end = bi + c.len_utf8();
        match out.last_mut() {
            Some(r) if r.end == bi => r.end = end,
            _ => out.push(bi..end),
        }
    }
    out
}

/// One visible result: the entry and the title ranges to highlight.
type Hit = (usize, Vec<Range<usize>>);
/// A match before display: score, entry, matched title chars.
type Scored = (i32, usize, Vec<usize>);

/// Ranks `entries` for `query` and groups them in display order.
pub(crate) fn rank(entries: &[Entry], mode: Mode, query: &str) -> Vec<(Group, Vec<Hit>)> {
    let (commands_only, query) = match query.trim_start().strip_prefix('>') {
        Some(rest) => (true, rest),
        None => (mode == Mode::Commands, query),
    };
    let tokens: Vec<Vec<char>> = query.split_whitespace().map(lower).collect();
    let mut groups: Vec<(Group, Vec<Scored>)> = Vec::new();
    for (ix, e) in entries.iter().enumerate() {
        if commands_only && e.group != Group::Commands {
            continue;
        }
        let (score, marks) = if tokens.is_empty() {
            (0, Vec::new())
        } else {
            match score_entry(e, &tokens) {
                Some(m) => m,
                None => continue,
            }
        };
        match groups.iter_mut().find(|(g, _)| *g == e.group) {
            Some((_, v)) => v.push((score, ix, marks)),
            None => groups.push((e.group, vec![(score, ix, marks)])),
        }
    }
    groups.sort_by_key(|(g, _)| *g);
    groups
        .into_iter()
        .filter_map(|(g, mut hits)| {
            let (idle, searching) = g.limits();
            let limit = match (tokens.is_empty(), commands_only, mode) {
                // Asking for a kind of thing shows all of it.
                (true, true, _) => usize::MAX,
                (true, _, Mode::Environments) => usize::MAX,
                (true, _, _) => idle,
                (false, _, _) => searching,
            };
            // Stable: equal scores keep the snapshot's order.
            hits.sort_by_key(|(s, _, _)| std::cmp::Reverse(*s));
            hits.truncate(limit);
            let hits: Vec<Hit> = hits
                .into_iter()
                .map(|(_, ix, marks)| (ix, char_ranges(&entries[ix].title, &marks)))
                .collect();
            (!hits.is_empty()).then_some((g, hits))
        })
        .collect()
}

/// Collects what the palette searches, in snapshot order.
fn snapshot(ws: &Workspace, mode: Mode, cx: &App) -> Vec<Entry> {
    let mut out = Vec::new();
    if mode == Mode::All {
        for (ix, tab) in ws.tabs.iter().enumerate() {
            let t = tab.read(cx);
            let url = t.spec(cx).map(|s| s.url).unwrap_or_default();
            let trailing = if ix == ws.active {
                Some(("current".into(), None))
            } else if t.dirty {
                Some(("unsaved".into(), None))
            } else {
                None
            };
            out.push(Entry::new(
                Group::Tabs,
                t.name.clone(),
                Some(t.method_label(cx)),
                url,
                "tab",
                trailing,
                false,
                Target::Tab(ix),
            ));
        }
        for c in &ws.collections {
            let mut path = vec![c.name.clone()];
            requests(&c.id, &c.items, &mut path, &mut out);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        for e in &ws.history_items {
            let (status, code) = match &e.outcome {
                Outcome::Response { status, .. } => (status.to_string(), Some(*status)),
                Outcome::Failed { .. } => ("ERR".to_string(), Some(0)),
            };
            out.push(Entry::new(
                Group::History,
                e.spec.url.clone(),
                Some(e.spec.method.as_str().to_string().into()),
                "",
                "history recent",
                Some((
                    format!("{status} · {}", crate::sidebar::ago(now - e.at_ms)).into(),
                    code,
                )),
                false,
                Target::History(e.id),
            ));
        }
    }
    if mode != Mode::Commands {
        out.push(Entry::new(
            Group::Environments,
            crate::workspace::NO_ENVIRONMENT,
            None,
            "",
            "environment env none",
            None,
            ws.active_env.is_none(),
            Target::Environment(None),
        ));
        for e in &ws.environments {
            let n = e.vars.len();
            out.push(Entry::new(
                Group::Environments,
                e.name.clone(),
                None,
                format!("{n} variable{}", if n == 1 { "" } else { "s" }),
                "environment env",
                None,
                ws.active_env.as_deref() == Some(e.id.as_str()),
                Target::Environment(Some(e.id.clone())),
            ));
        }
    }
    if mode != Mode::Environments {
        for c in crate::commands::all() {
            out.push(Entry::new(
                Group::Commands,
                c.label,
                None,
                "",
                &c.keywords.join(" "),
                None,
                false,
                Target::Command(c.action),
            ));
        }
    }
    out
}

fn requests(cid: &str, items: &[Item], path: &mut Vec<String>, out: &mut Vec<Entry>) {
    for item in items {
        match item {
            Item::Request(r) => out.push(Entry::new(
                Group::Requests,
                r.name.clone(),
                Some(r.spec.method.as_str().to_string().into()),
                r.spec.url.clone(),
                &path.join(" "),
                Some((path.join(" / ").into(), None)),
                false,
                Target::Request(Origin {
                    collection_id: cid.to_string(),
                    request_id: r.id.clone(),
                }),
            )),
            Item::Folder(f) => {
                path.push(f.name.clone());
                requests(cid, &f.items, path, out);
                path.pop();
            }
        }
    }
}

pub struct CommandPalette {
    workspace: WeakEntity<Workspace>,
    state: Entity<CommandState>,
    mode: Mode,
    entries: Vec<Entry>,
    results: Vec<(Group, Vec<Hit>)>,
}

/// Opens the palette over the workspace.
pub fn open(ws: &Workspace, mode: Mode, window: &mut Window, cx: &mut Context<Workspace>) {
    let entries = snapshot(ws, mode, cx);
    let workspace = cx.entity().downgrade();
    let palette = cx.new(|cx| {
        let state = cx.new(|cx| CommandState::new(window, cx));
        let results = rank(&entries, mode, "");
        CommandPalette {
            workspace,
            state,
            mode,
            entries,
            results,
        }
    });
    let state = palette.read(cx).state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .w(px(640.))
            .margin_top(px(72.))
            .close_button(false)
            .p_1()
            .child(palette.clone())
    });
    state.update(cx, |s, cx| {
        if mode == Mode::Commands {
            s.set_query(">", window, cx);
        }
        s.focus(window, cx);
    });
}

impl CommandPalette {
    fn query_changed(&mut self, query: &str, cx: &mut Context<Self>) {
        self.results = rank(&self.entries, self.mode, query);
        cx.notify();
    }

    fn confirm(&mut self, ix: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some((entry, _)) = self
            .results
            .get(ix.section)
            .and_then(|(_, hits)| hits.get(ix.row))
        else {
            return;
        };
        let target = self.entries[*entry].target.clone();
        let ws = self.workspace.clone();
        window.close_dialog(cx);
        // Run once the dialog has handed focus back to the workspace.
        window.defer(cx, move |window, cx| {
            ws.update(cx, |ws, cx| ws.run_palette_target(target, window, cx))
                .ok();
        });
    }

    fn row(&self, e: &Entry, marks: &[Range<usize>], cx: &App) -> CommandItem {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let accent = theme.primary;
        let title = e.title.clone();
        let highlights: Vec<(Range<usize>, HighlightStyle)> = marks
            .iter()
            .map(|r| {
                (
                    r.clone(),
                    HighlightStyle {
                        color: Some(accent),
                        font_weight: Some(FontWeight::SEMIBOLD),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let method = e.method.clone().map(|m| (style::method_color(&m, cx), m));
        let detail = e.detail.clone();
        let trailing = e.trailing.clone().map(|(text, code)| {
            let color = match code {
                Some(0) => style::failure(cx),
                Some(c) => style::status_color(c, cx),
                None => muted,
            };
            (text, color)
        });
        let checked = e.checked;
        let check_color = style::success(cx);
        let action = match &e.target {
            Target::Command(make) => Some(make()),
            _ => None,
        };
        CommandItem::new()
            .label(e.title.clone())
            .child(move |window, _| {
                let kbd = action
                    .as_ref()
                    .and_then(|a| Kbd::binding_for_action(a.as_ref(), Some("Workspace"), window));
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .when_some(method.clone(), |el, (color, m)| {
                        el.child(
                            div()
                                .w(px(52.))
                                .flex_none()
                                .text_xs()
                                .font_family(style::MONO)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(m),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(300.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(fg)
                            .child(
                                StyledText::new(title.clone()).with_highlights(highlights.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(muted)
                            .child(detail.clone()),
                    )
                    .when_some(trailing.clone(), |el, (text, color)| {
                        el.child(
                            div()
                                .flex_none()
                                .max_w(px(180.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(color)
                                .child(text),
                        )
                    })
                    .when(checked, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(check_color)
                                .child("✓"),
                        )
                    })
                    .when_some(kbd, |el, k| el.child(k.flex_none()))
            })
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let me = cx.entity().downgrade();
        let on_query = me.clone();
        let mut command = Command::new(&self.state)
            .large()
            .bordered(false)
            .filterable(false)
            .max_h(px(420.))
            .placeholder(match self.mode {
                Mode::Environments => "Switch environment…",
                _ => "Search requests, tabs, history and commands (> for commands)",
            })
            .empty(|_, _, cx| {
                div()
                    .py_6()
                    .w_full()
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Nothing matches.")
            })
            .on_query(move |q, _, cx| {
                on_query.update(cx, |p, cx| p.query_changed(q, cx)).ok();
            })
            .on_confirm(move |ix, window, cx| {
                me.update(cx, |p, cx| p.confirm(ix, window, cx)).ok();
            });
        for (group, hits) in &self.results {
            let items: Vec<CommandItem> = hits
                .iter()
                .map(|(ix, marks)| self.row(&self.entries[*ix], marks, cx))
                .collect();
            command = command.group(CommandGroup::new().label(group.label()).items(items));
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Group, Mode, Target, char_ranges, fuzzy, lower, rank};

    fn e(group: Group, title: &str, detail: &str, extra: &str) -> Entry {
        Entry::new(
            group,
            title.to_string(),
            None,
            detail.to_string(),
            extra,
            None,
            false,
            Target::Tab(0),
        )
    }

    fn titles(entries: &[Entry], mode: Mode, q: &str) -> Vec<String> {
        rank(entries, mode, q)
            .into_iter()
            .flat_map(|(_, hits)| hits)
            .map(|(ix, _)| entries[ix].title.to_string())
            .collect()
    }

    #[test]
    fn substring_beats_scattered_and_prefers_word_starts() {
        let q = lower("user");
        let a = fuzzy(&q, &lower("Get user")).unwrap().0;
        let b = fuzzy(&q, &lower("Superuser")).unwrap().0;
        let c = fuzzy(&q, &lower("Update super record"))
            .map(|m| m.0)
            .unwrap_or(0);
        assert!(a > b, "{a} vs {b}");
        assert!(b > c, "{b} vs {c}");
    }

    #[test]
    fn subsequence_finds_initials_but_not_noise() {
        assert!(fuzzy(&lower("nrt"), &lower("New request tab")).is_some());
        assert!(fuzzy(&lower("xyz"), &lower("New request tab")).is_none());
        // Word initials inside a URL count, scattered letters do not.
        assert!(fuzzy(&lower("aeo"), &lower("https://api.example.com/v1/orders")).is_some());
        assert!(fuzzy(&lower("hsx"), &lower("https://api.example.com/v1/orders")).is_none());
    }

    #[test]
    fn every_token_must_match_and_url_counts() {
        let entries = vec![
            e(
                Group::Requests,
                "List orders",
                "https://shop.test/v1/orders",
                "Shop GET",
            ),
            e(
                Group::Requests,
                "Create order",
                "https://shop.test/v1/orders",
                "Shop POST",
            ),
            e(
                Group::Requests,
                "Login",
                "https://auth.test/token",
                "Auth POST",
            ),
        ];
        assert_eq!(titles(&entries, Mode::All, "post order"), ["Create order"]);
        assert_eq!(titles(&entries, Mode::All, "auth.test"), ["Login"]);
        assert!(titles(&entries, Mode::All, "nothing here").is_empty());
    }

    #[test]
    fn groups_keep_their_order_and_limits() {
        let mut entries = vec![e(Group::Commands, "Send request", "", "run")];
        for i in 0..80 {
            entries.push(e(Group::Requests, &format!("Request {i}"), "", ""));
        }
        entries.push(e(Group::Tabs, "Request tab", "", ""));
        let ranked = rank(&entries, Mode::All, "request");
        let groups: Vec<Group> = ranked.iter().map(|(g, _)| *g).collect();
        assert_eq!(groups, [Group::Tabs, Group::Requests, Group::Commands]);
        assert_eq!(ranked[1].1.len(), 50);
        // No query: saved requests stay out of the way.
        assert!(
            rank(&entries, Mode::All, "")
                .iter()
                .all(|(g, _)| *g != Group::Requests)
        );
    }

    #[test]
    fn prefix_narrows_to_commands() {
        let entries = vec![
            e(Group::Requests, "Send invoice", "", ""),
            e(Group::Commands, "Send request", "", ""),
        ];
        assert_eq!(titles(&entries, Mode::All, ">send"), ["Send request"]);
        assert_eq!(titles(&entries, Mode::All, "send").len(), 2);
        assert_eq!(titles(&entries, Mode::Commands, "send"), ["Send request"]);
    }

    #[test]
    fn highlights_are_byte_ranges() {
        // "ü" and "ß" are two bytes each, so chars 6..8 ("us") are bytes 8..10.
        assert_eq!(char_ranges("Grüße user", &[0, 1, 2, 6, 7]), [0..4, 8..10]);
    }
}
