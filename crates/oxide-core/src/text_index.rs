//! Sparse line index over a large text, for virtualized viewers.
//!
//! Lives in the core so that the desktop viewer and a future CLI pager share it.

use std::sync::Arc;

/// Every `STRIDE`-th line start is stored; other lines are found by scanning
/// forward from the nearest checkpoint. For 25M lines this is ~3 MB of index
/// instead of ~100 MB, and a lookup scans at most `STRIDE` short lines.
const STRIDE: usize = 32;

/// Text plus a sparse line index. Built off the UI thread.
pub struct IndexedText {
    text: Arc<str>,
    checkpoints: Vec<u32>,
    line_count: usize,
}

impl IndexedText {
    pub fn new(text: Arc<str>) -> Self {
        assert!(text.len() < u32::MAX as usize, "text too large to index");
        let mut checkpoints = Vec::with_capacity(text.len() / (STRIDE * 16) + 1);
        checkpoints.push(0);
        let mut line_count = 1;
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                if line_count % STRIDE == 0 {
                    checkpoints.push(i as u32 + 1);
                }
                line_count += 1;
            }
        }
        Self {
            text,
            checkpoints,
            line_count,
        }
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn line(&self, ix: usize) -> &str {
        let bytes = self.text.as_bytes();
        let mut start = self.checkpoints[ix / STRIDE] as usize;
        for _ in 0..ix % STRIDE {
            start += bytes[start..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(bytes.len() - start, |p| p + 1);
        }
        let end = bytes[start..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |p| start + p);
        let line = &self.text[start..end];
        line.strip_suffix('\r').unwrap_or(line)
    }
}

/// A search hit: byte range within line `line` (as returned by [`IndexedText::line`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextMatch {
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Default)]
pub struct SearchResult {
    /// In text order.
    pub matches: Vec<TextMatch>,
    /// More matches exist than `limit`.
    pub truncated: bool,
}

impl IndexedText {
    /// Finds `query` literally (no pattern syntax), optionally ignoring case.
    /// Runs in one pass over the text; call it off the UI thread.
    pub fn search(&self, query: &str, case_sensitive: bool, limit: usize) -> SearchResult {
        let query = query.trim_matches(['\n', '\r']);
        let mut result = SearchResult::default();
        if query.is_empty() || query.contains('\n') {
            return result;
        }
        let Ok(re) = regex::bytes::RegexBuilder::new(&regex::escape(query))
            .case_insensitive(!case_sensitive)
            .unicode(!case_sensitive)
            .build()
        else {
            return result;
        };
        let bytes = self.text.as_bytes();
        let (mut line, mut line_start, mut pos) = (0usize, 0usize, 0usize);
        for m in re.find_iter(bytes) {
            if result.matches.len() == limit {
                result.truncated = true;
                break;
            }
            let between = &bytes[pos..m.start()];
            line += memchr::memchr_iter(b'\n', between).count();
            if let Some(nl) = memchr::memrchr(b'\n', between) {
                line_start = pos + nl + 1;
            }
            pos = m.start();
            result.matches.push(TextMatch {
                line,
                start: m.start() - line_start,
                end: m.end() - line_start,
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_lines() {
        let t = IndexedText::new("a\nbb\r\n\nlast".into());
        assert_eq!(t.line_count(), 4);
        assert_eq!(t.line(0), "a");
        assert_eq!(t.line(1), "bb");
        assert_eq!(t.line(2), "");
        assert_eq!(t.line(3), "last");
        let t = IndexedText::new("x\n".into());
        assert_eq!(t.line_count(), 2);
        assert_eq!(t.line(1), "");
        // Across checkpoints.
        let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let t = IndexedText::new(text.into());
        assert_eq!(t.line_count(), 1001);
        for i in [0, 31, 32, 33, 63, 64, 500, 999] {
            assert_eq!(t.line(i), format!("line {i}"));
        }
        assert_eq!(t.line(1000), "");
    }

    #[test]
    fn search_finds_lines_and_columns() {
        let text: String = (0..100).map(|i| format!("row {i} Item item\n")).collect();
        let t = IndexedText::new(text.into());
        let r = t.search("item", true, 1000);
        assert_eq!(r.matches.len(), 100);
        assert_eq!(
            r.matches[0],
            TextMatch {
                line: 0,
                start: 11,
                end: 15
            }
        );
        assert_eq!(r.matches[99].line, 99);
        assert_eq!(&t.line(42)[r.matches[42].start..r.matches[42].end], "item");

        let r = t.search("ITEM", false, 1000);
        assert_eq!(r.matches.len(), 200);
        assert_eq!(
            r.matches[1],
            TextMatch {
                line: 0,
                start: 11,
                end: 15
            }
        );

        let r = t.search("item", false, 10);
        assert_eq!(r.matches.len(), 10);
        assert!(r.truncated);

        // Pattern characters are literal.
        let t = IndexedText::new("a.b axb\n(x)".into());
        assert_eq!(t.search("a.b", true, 10).matches.len(), 1);
        assert_eq!(
            t.search("(x)", true, 10).matches[0],
            TextMatch {
                line: 1,
                start: 0,
                end: 3
            }
        );
        assert!(t.search("", true, 10).matches.is_empty());
    }
}
