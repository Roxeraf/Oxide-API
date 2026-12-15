//! A compact, navigable index over a JSON document, for tree views.
//!
//! Instead of a value tree (`serde_json::Value` costs several times the input
//! size), each node stores byte ranges into the original text plus links to its
//! parent, first child and next sibling. Values are therefore shown exactly as
//! the server sent them (number spelling, escapes).
//!
//! The parser expects valid JSON (validate first with
//! [`crate::format::validate_json`]); on invalid input it returns an error
//! instead of a partial tree.

use std::sync::Arc;

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonKind {
    Object,
    Array,
    String,
    Number,
    Bool,
    Null,
}

#[derive(Clone, Copy, Debug)]
pub struct JsonNode {
    pub kind: JsonKind,
    /// Byte range of the key token without quotes; `key_start == key_end == NONE` for none.
    key_start: u32,
    key_end: u32,
    /// Byte range of the value (whole container including brackets).
    start: u32,
    end: u32,
    parent: u32,
    first_child: u32,
    next_sibling: u32,
    pub child_count: u32,
}

pub struct JsonTree {
    text: Arc<str>,
    nodes: Vec<JsonNode>,
}

pub type NodeId = u32;

impl JsonTree {
    /// Builds the index. Linear in the input size.
    pub fn parse(text: Arc<str>) -> Result<Self, String> {
        if text.len() >= NONE as usize {
            return Err("document too large for the tree view".into());
        }
        let mut nodes: Vec<JsonNode> = Vec::new();
        {
            let b = text.as_bytes();
            let mut pos = 0usize;
            // Open containers: (node id, last child id).
            let mut stack: Vec<(u32, u32)> = Vec::new();
            let mut pending_key: Option<(u32, u32)> = None;
            let err = |pos: usize, what: &str| format!("invalid JSON at byte {pos}: {what}");

            loop {
                while pos < b.len() && b[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos >= b.len() {
                    break;
                }
                match b[pos] {
                    b',' => {
                        pos += 1;
                        continue;
                    }
                    b'}' | b']' => {
                        let (id, _) = stack.pop().ok_or_else(|| err(pos, "unexpected close"))?;
                        nodes[id as usize].end = pos as u32 + 1;
                        pos += 1;
                        if stack.is_empty() {
                            break;
                        }
                        continue;
                    }
                    _ => {}
                }
                let parent = stack.last().map(|(id, _)| *id).unwrap_or(NONE);
                if parent == NONE && !nodes.is_empty() {
                    return Err(err(pos, "data after the document"));
                }
                // Inside an object a value must be preceded by `"key":`.
                if parent != NONE
                    && nodes[parent as usize].kind == JsonKind::Object
                    && pending_key.is_none()
                {
                    if b[pos] != b'"' {
                        return Err(err(pos, "expected a key"));
                    }
                    let end = scan_string(b, pos).ok_or_else(|| err(pos, "unterminated key"))?;
                    pending_key = Some((pos as u32 + 1, end as u32 - 1));
                    pos = end;
                    while pos < b.len() && b[pos].is_ascii_whitespace() {
                        pos += 1;
                    }
                    if b.get(pos) != Some(&b':') {
                        return Err(err(pos, "expected ':'"));
                    }
                    pos += 1;
                    continue;
                }
                let start = pos;
                let (kind, end) = match b[pos] {
                    b'{' => (JsonKind::Object, pos + 1),
                    b'[' => (JsonKind::Array, pos + 1),
                    b'"' => (
                        JsonKind::String,
                        scan_string(b, pos).ok_or_else(|| err(pos, "unterminated string"))?,
                    ),
                    b'-' | b'0'..=b'9' => {
                        let mut e = pos + 1;
                        while e < b.len()
                            && matches!(b[e], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                        {
                            e += 1;
                        }
                        (JsonKind::Number, e)
                    }
                    b't' if b[pos..].starts_with(b"true") => (JsonKind::Bool, pos + 4),
                    b'f' if b[pos..].starts_with(b"false") => (JsonKind::Bool, pos + 5),
                    b'n' if b[pos..].starts_with(b"null") => (JsonKind::Null, pos + 4),
                    _ => return Err(err(pos, "unexpected character")),
                };
                let id = nodes.len() as u32;
                let (key_start, key_end) = pending_key.take().unwrap_or((NONE, NONE));
                nodes.push(JsonNode {
                    kind,
                    key_start,
                    key_end,
                    start: start as u32,
                    end: end as u32,
                    parent,
                    first_child: NONE,
                    next_sibling: NONE,
                    child_count: 0,
                });
                if let Some((p, last)) = stack.last_mut() {
                    if *last == NONE {
                        nodes[*p as usize].first_child = id;
                    } else {
                        nodes[*last as usize].next_sibling = id;
                    }
                    nodes[*p as usize].child_count += 1;
                    *last = id;
                }
                pos = end;
                if matches!(kind, JsonKind::Object | JsonKind::Array) {
                    stack.push((id, NONE));
                } else if parent == NONE {
                    break;
                }
            }
            if !stack.is_empty() {
                return Err("invalid JSON: unclosed object or array".into());
            }
            if b[pos.min(b.len())..]
                .iter()
                .any(|c| !c.is_ascii_whitespace())
            {
                return Err(err(pos, "data after the document"));
            }
            if nodes.is_empty() {
                return Err("empty document".into());
            }
        }
        nodes.shrink_to_fit();
        Ok(Self { text, nodes })
    }

    pub fn root(&self) -> NodeId {
        0
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: NodeId) -> &JsonNode {
        &self.nodes[id as usize]
    }

    pub fn is_container(&self, id: NodeId) -> bool {
        matches!(self.node(id).kind, JsonKind::Object | JsonKind::Array)
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut next = self.node(id).first_child;
        std::iter::from_fn(move || {
            (next != NONE).then(|| {
                let cur = next;
                next = self.nodes[cur as usize].next_sibling;
                cur
            })
        })
    }

    /// The key as written (escapes not decoded), for object members.
    pub fn key(&self, id: NodeId) -> Option<&str> {
        let n = self.node(id);
        (n.key_start != NONE).then(|| &self.text[n.key_start as usize..n.key_end as usize])
    }

    /// Position among the parent's children.
    pub fn index_in_parent(&self, id: NodeId) -> Option<usize> {
        let parent = self.node(id).parent;
        (parent != NONE).then(|| self.children(parent).position(|c| c == id).unwrap_or(0))
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let p = self.node(id).parent;
        (p != NONE).then_some(p)
    }

    /// The value exactly as in the document (containers unformatted, strings with quotes).
    pub fn raw(&self, id: NodeId) -> &str {
        let n = self.node(id);
        &self.text[n.start as usize..n.end as usize]
    }

    /// What "Copy value" should put on the clipboard: strings decoded, everything else raw.
    pub fn copy_text(&self, id: NodeId) -> String {
        let raw = self.raw(id);
        if self.node(id).kind == JsonKind::String {
            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.to_string())
        } else {
            raw.to_string()
        }
    }

    /// JSONPath of a node, e.g. `$.items[0].sku` or `$['a key']`.
    pub fn path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut cur = id;
        while let Some(parent) = self.parent(cur) {
            match self.key(cur) {
                Some(k) => {
                    let plain = !k.is_empty()
                        && !k.starts_with(|c: char| c.is_ascii_digit())
                        && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                    if plain {
                        parts.push(format!(".{k}"));
                    } else {
                        // Decode JSON escapes, then quote for JSONPath.
                        let decoded = serde_json::from_str::<String>(&format!("\"{k}\""))
                            .unwrap_or_else(|_| k.to_string());
                        parts.push(format!(
                            "['{}']",
                            decoded.replace('\\', "\\\\").replace('\'', "\\'")
                        ));
                    }
                }
                None => parts.push(format!("[{}]", self.index_in_parent(cur).unwrap_or(0))),
            }
            cur = parent;
        }
        parts.push("$".into());
        parts.reverse();
        parts.concat()
    }
}

/// Returns the index just past the closing quote of the string starting at `start`.
fn scan_string(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#" {"id": 1042, "a key": "x\"y", "items": [{"sku": "OX-1", "qty": 2}, {}, []],
        "price": -1.5e3, "ok": true, "none": null, "nested": {"deep": {"v": "ü"}}} "#;

    #[test]
    fn structure_keys_and_raw_values() {
        let t = JsonTree::parse(DOC.into()).unwrap();
        let root = t.root();
        assert_eq!(t.node(root).kind, JsonKind::Object);
        assert_eq!(t.node(root).child_count, 7);
        let kids: Vec<_> = t.children(root).collect();
        let keys: Vec<_> = kids.iter().map(|c| t.key(*c).unwrap()).collect();
        assert_eq!(
            keys,
            ["id", "a key", "items", "price", "ok", "none", "nested"]
        );
        assert_eq!(t.raw(kids[0]), "1042");
        assert_eq!(t.raw(kids[1]), r#""x\"y""#);
        assert_eq!(t.copy_text(kids[1]), "x\"y");
        assert_eq!(t.raw(kids[3]), "-1.5e3");
        assert_eq!(t.node(kids[4]).kind, JsonKind::Bool);
        assert_eq!(t.node(kids[5]).kind, JsonKind::Null);

        let items = kids[2];
        assert_eq!(t.node(items).kind, JsonKind::Array);
        assert_eq!(t.node(items).child_count, 3);
        let first = t.children(items).next().unwrap();
        assert_eq!(t.raw(first), r#"{"sku": "OX-1", "qty": 2}"#);
        let empties: Vec<_> = t.children(items).skip(1).map(|c| t.raw(c)).collect();
        assert_eq!(empties, ["{}", "[]"]);
        assert_eq!(t.raw(root), DOC.trim());
    }

    #[test]
    fn paths() {
        let t = JsonTree::parse(DOC.into()).unwrap();
        let kids: Vec<_> = t.children(t.root()).collect();
        assert_eq!(t.path(t.root()), "$");
        assert_eq!(t.path(kids[0]), "$.id");
        assert_eq!(t.path(kids[1]), "$['a key']");
        let first = t.children(kids[2]).next().unwrap();
        let sku = t.children(first).next().unwrap();
        assert_eq!(t.path(sku), "$.items[0].sku");
        let third = t.children(kids[2]).nth(2).unwrap();
        assert_eq!(t.path(third), "$.items[2]");
    }

    #[test]
    fn scalars_and_errors() {
        let t = JsonTree::parse("  \"just a string\" ".into()).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t.copy_text(0), "just a string");
        let t = JsonTree::parse("[1,[2,[3]]]".into()).unwrap();
        assert_eq!(t.len(), 6);
        assert!(JsonTree::parse("[1, 2".into()).is_err());
        assert!(JsonTree::parse("{\"a\" 1}".into()).is_err());
        assert!(JsonTree::parse("{} {}".into()).is_err());
        assert!(JsonTree::parse("   ".into()).is_err());
    }
}
