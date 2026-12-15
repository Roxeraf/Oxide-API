//! Read-only, virtualized viewer for very large text.
//!
//! The code editor component is designed for documents up to ~50k lines. Large
//! responses (pretty-printed JSON easily reaches millions of lines) are shown
//! here instead: the text is indexed once by line offsets (on a background
//! thread) and only the visible rows are laid out, via GPUI's `uniform_list`.

use std::ops::Range;
use std::sync::Arc;

use oxide_core::text_index::IndexedText;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

use crate::style::MONO;

/// Lines longer than this are cut for display; the full text stays available
/// for copy and save.
const MAX_DISPLAY_LINE: usize = 2_000;

pub struct LargeTextView {
    text: Arc<IndexedText>,
    scroll: UniformListScrollHandle,
}

impl LargeTextView {
    pub fn new(text: Arc<IndexedText>) -> Self {
        Self {
            text,
            scroll: UniformListScrollHandle::new(),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let gutter_w = px(8. * (self.text.line_count().to_string().len() as f32 + 1.));
        let muted = cx.theme().muted_foreground;
        range
            .map(|ix| {
                let line = self.text.line(ix);
                let shown: SharedString = if line.len() > MAX_DISPLAY_LINE {
                    let mut cut = MAX_DISPLAY_LINE;
                    while !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    format!("{} … (+{} bytes)", &line[..cut], line.len() - cut).into()
                } else {
                    SharedString::from(line.to_string())
                };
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
                    .child(div().whitespace_nowrap().child(shown))
            })
            .collect()
    }
}

impl Render for LargeTextView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.text.line_count();
        div()
            .size_full()
            .font_family(MONO)
            .text_size(px(13.))
            .child(
                uniform_list("large-text", count, cx.processor(Self::render_rows))
                    .track_scroll(&self.scroll)
                    .size_full()
                    .px_2(),
            )
    }
}
