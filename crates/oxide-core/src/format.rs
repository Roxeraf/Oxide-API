//! Response body inspection and formatting.
//!
//! JSON pretty printing works on the raw bytes instead of a parsed value tree:
//! it keeps key order, number spelling and string escapes exactly as the
//! server sent them, runs in O(n) with a single output allocation, and does not
//! build a DOM (important for 100 MB responses). Validation is done separately
//! with `serde_json` into `IgnoredAny`, which allocates nothing per value.

use serde::de::IgnoredAny;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    Json,
    Xml,
    Html,
    Text,
    Binary,
    Empty,
}

impl BodyKind {
    /// Language id for the editor's syntax highlighter.
    pub fn language(self) -> &'static str {
        match self {
            BodyKind::Json => "json",
            // No XML grammar is bundled; the HTML grammar covers tags,
            // attributes, comments and CDATA well enough for display.
            BodyKind::Xml | BodyKind::Html => "html",
            _ => "plaintext",
        }
    }
}

/// Classifies a body by `Content-Type`, falling back to sniffing the first bytes.
pub fn detect_kind(content_type: Option<&str>, body: &[u8]) -> BodyKind {
    if body.is_empty() {
        return BodyKind::Empty;
    }
    if let Some(ct) = content_type {
        let essence = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if essence == "application/json" || essence.ends_with("+json") || essence == "text/json" {
            return BodyKind::Json;
        }
        if essence == "text/html" {
            return BodyKind::Html;
        }
        if essence.ends_with("/xml") || essence.ends_with("+xml") {
            return BodyKind::Xml;
        }
        if essence.starts_with("image/")
            || essence.starts_with("audio/")
            || essence.starts_with("video/")
            || essence == "application/octet-stream"
            || essence == "application/pdf"
            || essence == "application/zip"
        {
            return BodyKind::Binary;
        }
    }
    let head = &body[..body.len().min(1024)];
    if std::str::from_utf8(head).is_err()
        && std::str::from_utf8(&head[..head.len().saturating_sub(3)]).is_err()
        || head.contains(&0)
    {
        return BodyKind::Binary;
    }
    let first = head.iter().copied().find(|b| !b.is_ascii_whitespace());
    match first {
        Some(b'{') | Some(b'[') => BodyKind::Json,
        Some(b'<') => {
            let lower = String::from_utf8_lossy(head).to_ascii_lowercase();
            if lower.contains("<html") || lower.contains("<!doctype html") {
                BodyKind::Html
            } else {
                BodyKind::Xml
            }
        }
        _ => BodyKind::Text,
    }
}

/// Checks that `body` is syntactically valid JSON. Returns a readable error
/// with line and column on failure.
pub fn validate_json(body: &[u8]) -> Result<(), String> {
    serde_json::from_slice::<IgnoredAny>(body)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Pretty prints XML with two-space indentation.
///
/// Tags, attributes, text and entity references are copied verbatim (no
/// unescaping, no attribute reordering); only whitespace between elements is
/// changed. Elements that contain only text stay on one line. Whitespace-only
/// text between elements is dropped; in mixed content the text is moved to its
/// own line, so the raw view remains the reference for exact whitespace.
///
/// DTDs are copied, never interpreted: no entity expansion, nothing is fetched.
pub fn pretty_xml(body: &str) -> Result<String, String> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(body);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = true;

    let mut out = String::with_capacity(body.len() + body.len() / 4);
    // Per open element: whether it has child nodes on their own lines.
    let mut stack: Vec<bool> = Vec::new();
    // The last thing written was a start tag or inline text of the current element.
    let mut inline = false;

    fn line(out: &mut String, depth: usize) {
        // Text before a child on a new line (mixed content) loses its
        // trailing whitespace, so formatting twice gives the same result.
        out.truncate(out.trim_end().len());
        if !out.is_empty() {
            out.push('\n');
        }
        for _ in 0..depth {
            out.push_str("  ");
        }
    }
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();

    loop {
        let event = reader
            .read_event()
            .map_err(|e| format!("Invalid XML at byte {}: {e}", reader.error_position()))?;
        // A child node on its own line: the parent is no longer text-only.
        let block = |out: &mut String, stack: &mut Vec<bool>| {
            if let Some(has_children) = stack.last_mut() {
                *has_children = true;
            }
            line(out, stack.len());
        };
        match event {
            Event::Eof => break,
            Event::Start(e) => {
                block(&mut out, &mut stack);
                out.push('<');
                out.push_str(&text(&e));
                out.push('>');
                stack.push(false);
                inline = true;
            }
            Event::End(e) => {
                let has_children = stack.pop().unwrap_or(false);
                if has_children || !inline {
                    line(&mut out, stack.len());
                }
                out.push_str("</");
                out.push_str(&text(&e));
                out.push('>');
                inline = false;
            }
            Event::Empty(e) => {
                block(&mut out, &mut stack);
                out.push('<');
                out.push_str(&text(&e));
                out.push_str("/>");
                inline = false;
            }
            Event::Text(e) => {
                let t = text(&e);
                if t.trim().is_empty() {
                    continue;
                }
                let only_text_so_far = inline && stack.last() == Some(&false);
                if only_text_so_far {
                    out.push_str(&t);
                } else {
                    block(&mut out, &mut stack);
                    out.push_str(t.trim());
                    inline = false;
                }
            }
            Event::GeneralRef(e) => {
                let only_text_so_far = inline && stack.last() == Some(&false);
                if !only_text_so_far {
                    block(&mut out, &mut stack);
                    inline = false;
                }
                out.push('&');
                out.push_str(&text(&e));
                out.push(';');
            }
            Event::CData(e) => {
                block(&mut out, &mut stack);
                out.push_str("<![CDATA[");
                out.push_str(&text(&e));
                out.push_str("]]>");
                inline = false;
            }
            Event::Comment(e) => {
                block(&mut out, &mut stack);
                out.push_str("<!--");
                out.push_str(&text(&e));
                out.push_str("-->");
                inline = false;
            }
            Event::Decl(e) => {
                block(&mut out, &mut stack);
                out.push_str("<?");
                out.push_str(&text(&e));
                out.push_str("?>");
            }
            Event::PI(e) => {
                block(&mut out, &mut stack);
                out.push_str("<?");
                out.push_str(&text(&e));
                out.push_str("?>");
                inline = false;
            }
            Event::DocType(e) => {
                block(&mut out, &mut stack);
                out.push_str("<!DOCTYPE ");
                out.push_str(text(&e).trim_start());
                out.push('>');
            }
        }
    }
    if !stack.is_empty() {
        return Err(format!(
            "Invalid XML: {} element(s) not closed",
            stack.len()
        ));
    }
    out.push('\n');
    Ok(out)
}

/// Pretty prints JSON with two-space indentation, preserving tokens verbatim.
///
/// The input is assumed to be valid JSON (see [`validate_json`]); on invalid
/// input the output is still well defined but may not be valid JSON.
/// Non-UTF-8 sequences are replaced with U+FFFD.
///
/// Runs two passes: the first computes the exact output size so the second
/// allocates once (no reallocation peaks for 100 MB inputs).
pub fn pretty_json(body: &[u8]) -> String {
    let mut counter = Counter(0);
    pretty_into(body, &mut counter);
    let mut out = Vec::with_capacity(counter.0);
    pretty_into(body, &mut out);
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

trait Sink {
    fn byte(&mut self, b: u8);
    fn bytes(&mut self, b: &[u8]);
    fn newline(&mut self, depth: usize);
}

struct Counter(usize);

impl Sink for Counter {
    fn byte(&mut self, _: u8) {
        self.0 += 1;
    }
    fn bytes(&mut self, b: &[u8]) {
        self.0 += b.len();
    }
    fn newline(&mut self, depth: usize) {
        self.0 += 1 + depth * 2;
    }
}

impl Sink for Vec<u8> {
    fn byte(&mut self, b: u8) {
        self.push(b);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.extend_from_slice(b);
    }
    fn newline(&mut self, depth: usize) {
        self.push(b'\n');
        self.resize(self.len() + depth * 2, b' ');
    }
}

fn pretty_into<S: Sink>(body: &[u8], out: &mut S) {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    // An opening bracket whose newline+indent is deferred until we know the
    // container is non-empty, so `{}` and `[]` stay compact.
    let mut pending_open = false;

    let mut i = 0;
    while i < body.len() {
        let b = body[i];
        i += 1;
        if in_string {
            // Copy the run of plain string bytes in one go.
            let run_end = body[i - 1..]
                .iter()
                .position(|c| *c == b'"' || *c == b'\\')
                .map_or(body.len(), |p| i - 1 + p);
            if run_end > i - 1 && !escaped {
                out.bytes(&body[i - 1..run_end]);
                i = run_end;
                continue;
            }
            out.byte(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        if b.is_ascii_whitespace() {
            continue;
        }
        if pending_open {
            pending_open = false;
            if b != b'}' && b != b']' {
                out.newline(depth);
            } else {
                depth = depth.saturating_sub(1);
                out.byte(b);
                continue;
            }
        }
        match b {
            b'"' => {
                in_string = true;
                out.byte(b);
            }
            b'{' | b'[' => {
                out.byte(b);
                depth += 1;
                pending_open = true;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                out.newline(depth);
                out.byte(b);
            }
            b',' => {
                out.byte(b);
                out.newline(depth);
            }
            b':' => out.bytes(b": "),
            _ => out.byte(b),
        }
    }
}

/// Human-readable byte size (`512 B`, `1.5 KB`, `12.3 MB`), base 1024.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// Human-readable duration (`850 µs`, `12 ms`, `1.24 s`).
pub fn human_duration(d: std::time::Duration) -> String {
    let us = d.as_micros();
    if us < 1000 {
        format!("{us} µs")
    } else if us < 10_000 {
        format!("{:.1} ms", us as f64 / 1000.0)
    } else if us < 1_000_000 {
        format!("{} ms", us / 1000)
    } else {
        format!("{:.2} s", d.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_basic() {
        let src = br#"{"a":1,"b":[1,2,{}],"c":{"d":"x, y: {z}","e":[]},"f":"q\"uote"}"#;
        let expected = r#"{
  "a": 1,
  "b": [
    1,
    2,
    {}
  ],
  "c": {
    "d": "x, y: {z}",
    "e": []
  },
  "f": "q\"uote"
}"#;
        assert_eq!(pretty_json(src), expected);
    }

    #[test]
    fn pretty_preserves_tokens_and_is_idempotent() {
        let src = br#"[1.0e10, 123456789012345678901234567890, "\u00e9\\", true, null]"#;
        let once = pretty_json(src);
        assert!(once.contains("1.0e10"));
        assert!(once.contains("123456789012345678901234567890"));
        assert!(once.contains(r#""\u00e9\\""#));
        assert_eq!(pretty_json(once.as_bytes()), once);
        // Semantically equal to the input.
        let a: serde_json::Value = serde_json::from_slice(src).unwrap();
        let b: serde_json::Value = serde_json::from_str(&once).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn pretty_scalars_and_whitespace() {
        assert_eq!(pretty_json(b"  42 \n"), "42");
        assert_eq!(pretty_json(b"\"a b\""), "\"a b\"");
        assert_eq!(pretty_json(b"{ }"), "{}");
    }

    #[test]
    fn validation() {
        assert!(validate_json(br#"{"a":[1,2]}"#).is_ok());
        let err = validate_json(b"{\"a\":\n tru}").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
    }

    #[test]
    fn kind_detection() {
        assert_eq!(
            detect_kind(Some("application/json; charset=utf-8"), b"{}"),
            BodyKind::Json
        );
        assert_eq!(
            detect_kind(Some("application/problem+json"), b"{}"),
            BodyKind::Json
        );
        assert_eq!(
            detect_kind(Some("application/soap+xml"), b"<a/>"),
            BodyKind::Xml
        );
        assert_eq!(detect_kind(Some("text/html"), b"<p>"), BodyKind::Html);
        assert_eq!(detect_kind(Some("image/png"), b"\x89PNG"), BodyKind::Binary);
        assert_eq!(detect_kind(None, b"  [1]"), BodyKind::Json);
        assert_eq!(detect_kind(None, b"<!DOCTYPE html><html>"), BodyKind::Html);
        assert_eq!(
            detect_kind(None, b"<?xml version=\"1.0\"?><a/>"),
            BodyKind::Xml
        );
        assert_eq!(detect_kind(Some("text/plain"), b"hello"), BodyKind::Text);
        assert_eq!(detect_kind(None, b"\x00\x01\x02"), BodyKind::Binary);
        assert_eq!(detect_kind(None, b""), BodyKind::Empty);
    }

    #[test]
    fn sizes_and_durations() {
        use std::time::Duration;
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(100 * 1024 * 1024), "100 MB");
        assert_eq!(human_duration(Duration::from_micros(850)), "850 µs");
        assert_eq!(human_duration(Duration::from_micros(2500)), "2.5 ms");
        assert_eq!(human_duration(Duration::from_millis(120)), "120 ms");
        assert_eq!(human_duration(Duration::from_millis(1240)), "1.24 s");
    }

    #[test]
    fn xml_pretty_keeps_tokens_and_indents() {
        let input = r#"<?xml version="1.0"?><!-- c --><orders count="2"><order id="1" note="a &amp; b"><sku>OX-1</sku><qty>2</qty><empty/></order><order id="2"><![CDATA[<raw>]]></order><p>Hello <b>you</b> &amp; me</p></orders>"#;
        let out = pretty_xml(input).unwrap();
        assert_eq!(
            out,
            r#"<?xml version="1.0"?>
<!-- c -->
<orders count="2">
  <order id="1" note="a &amp; b">
    <sku>OX-1</sku>
    <qty>2</qty>
    <empty/>
  </order>
  <order id="2">
    <![CDATA[<raw>]]>
  </order>
  <p>Hello
    <b>you</b>
    &amp;
    me
  </p>
</orders>
"#
        );
        // Already formatted input is stable.
        assert_eq!(pretty_xml(&out).unwrap(), out);
    }

    #[test]
    fn xml_errors_are_reported() {
        assert!(
            pretty_xml("<a><b></a>")
                .unwrap_err()
                .contains("Invalid XML")
        );
        assert!(pretty_xml("<a>").unwrap_err().contains("not closed"));
    }

    #[test]
    fn xml_doctype_is_not_expanded() {
        let input = r#"<!DOCTYPE r [<!ENTITY x SYSTEM "file:///etc/passwd">]><r>&x;</r>"#;
        let out = pretty_xml(input).unwrap();
        assert!(out.contains("<r>&x;</r>"), "{out}");
        assert!(!out.contains("root:"), "nothing is read");
    }
}
