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
}
