//! Suggestions for the key-value tables: common header names, typical
//! values for well-known headers and `{{variables}}`. Pure functions, no UI.

/// One entry in the suggestion list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// Text that replaces the query.
    pub insert: String,
    /// Shown on the right in muted text, e.g. a variable's value.
    pub detail: Option<String>,
}

const MAX_ITEMS: usize = 8;

/// Request headers people actually type, most common first.
pub const HEADER_NAMES: &[&str] = &[
    "Accept",
    "Authorization",
    "Content-Type",
    "User-Agent",
    "Cache-Control",
    "Cookie",
    "Accept-Encoding",
    "Accept-Language",
    "If-None-Match",
    "If-Match",
    "If-Modified-Since",
    "Idempotency-Key",
    "Origin",
    "Referer",
    "X-API-Key",
    "X-Request-ID",
    "X-Correlation-ID",
    "X-Forwarded-For",
    "X-Requested-With",
    "Accept-Charset",
    "Connection",
    "Content-Encoding",
    "Content-Language",
    "Content-Disposition",
    "Forwarded",
    "Pragma",
    "Prefer",
    "Range",
    "If-Range",
    "If-Unmodified-Since",
    "TE",
    "Upgrade",
    "Via",
    "DNT",
    "Access-Control-Request-Method",
    "Access-Control-Request-Headers",
];

const MIME_TYPES: &[&str] = &[
    "application/json",
    "application/xml",
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "text/plain",
    "text/html",
    "text/csv",
    "application/octet-stream",
    "application/problem+json",
    "application/ld+json",
    "application/graphql",
    "application/pdf",
];

/// Typical values for a header, if the header is well known.
fn header_values(name: &str) -> &'static [&'static str] {
    match name.to_ascii_lowercase().as_str() {
        "accept" => &[
            "application/json",
            "*/*",
            "application/xml",
            "text/plain",
            "text/html",
            "text/csv",
            "application/octet-stream",
            "application/problem+json",
        ],
        "content-type" => MIME_TYPES,
        "authorization" => &["Bearer {{token}}", "Basic ", "Bearer "],
        "cache-control" => &[
            "no-cache",
            "no-store",
            "max-age=0",
            "must-revalidate",
            "private",
            "public",
        ],
        "accept-encoding" => &["gzip, deflate, br", "gzip", "identity"],
        "accept-language" => &["en-US,en;q=0.9", "de-DE,de;q=0.9,en;q=0.8", "en", "de"],
        "connection" => &["keep-alive", "close"],
        "content-encoding" => &["gzip", "deflate", "br"],
        "pragma" => &["no-cache"],
        "prefer" => &["return=minimal", "return=representation", "respond-async"],
        "x-requested-with" => &["XMLHttpRequest"],
        "dnt" => &["1"],
        "access-control-request-method" => &["GET", "POST", "PUT", "PATCH", "DELETE"],
        _ => &[],
    }
}

/// Filters `options` by `query`: prefix matches first, then substring
/// matches, case-insensitive. An empty query keeps everything when `all`.
fn filter<'a>(options: impl IntoIterator<Item = &'a str>, query: &str, all: bool) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() && !all {
        return Vec::new();
    }
    let mut prefix = Vec::new();
    let mut inner = Vec::new();
    for o in options {
        let l = o.to_ascii_lowercase();
        if l == q {
            continue; // already typed in full
        }
        if l.starts_with(&q) {
            prefix.push(o.to_string());
        } else if l.contains(&q) {
            inner.push(o.to_string());
        }
    }
    prefix.extend(inner);
    prefix.truncate(MAX_ITEMS);
    prefix
}

/// Header names for the key column.
pub fn header_names(query: &str, all: bool) -> Vec<Suggestion> {
    filter(HEADER_NAMES.iter().copied(), query, all)
        .into_iter()
        .map(|insert| Suggestion {
            insert,
            detail: None,
        })
        .collect()
}

/// Typical values for header `name` in the value column.
pub fn values_for_header(name: &str, query: &str, all: bool) -> Vec<Suggestion> {
    filter(header_values(name.trim()).iter().copied(), query, all)
        .into_iter()
        .map(|insert| Suggestion {
            insert,
            detail: None,
        })
        .collect()
}

/// The unfinished `{{name` right before the cursor: byte offset of `{{` and
/// the partial name typed so far.
pub fn open_variable(before_cursor: &str) -> Option<(usize, &str)> {
    let start = before_cursor.rfind("{{")?;
    let partial = &before_cursor[start + 2..];
    if partial.contains("}}") || partial.contains(char::is_whitespace) {
        return None;
    }
    Some((start, partial))
}

/// Variables matching `partial`; `insert` is the bare name.
pub fn variables<'a>(
    vars: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    partial: &str,
) -> Vec<Suggestion> {
    let q = partial.to_ascii_lowercase();
    let mut prefix = Vec::new();
    let mut inner = Vec::new();
    for (name, value, secret) in vars {
        let l = name.to_ascii_lowercase();
        let s = Suggestion {
            insert: name.to_string(),
            detail: Some(if secret {
                "secret".to_string()
            } else {
                preview(value)
            }),
        };
        if l.starts_with(&q) {
            prefix.push(s);
        } else if l.contains(&q) {
            inner.push(s);
        }
    }
    prefix.extend(inner);
    prefix.truncate(MAX_ITEMS);
    prefix
}

fn preview(value: &str) -> String {
    const MAX: usize = 32;
    let mut out: String = value.chars().take(MAX).collect();
    if value.chars().count() > MAX {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_names_prefix_first() {
        let names: Vec<_> = header_names("con", false)
            .into_iter()
            .map(|s| s.insert)
            .collect();
        assert_eq!(names[0], "Content-Type");
        assert!(names.contains(&"Connection".to_string()));
        assert!(header_names("", false).is_empty());
        assert_eq!(header_names("", true).len(), MAX_ITEMS);
        // A name typed in full is not suggested again.
        assert!(
            !header_names("accept", false)
                .iter()
                .any(|s| s.insert == "Accept")
        );
    }

    #[test]
    fn values_follow_the_header() {
        let v = values_for_header("content-type", "json", false);
        assert_eq!(v[0].insert, "application/json"); // substring match
        assert!(values_for_header("X-Custom", "", true).is_empty());
    }

    #[test]
    fn open_variable_detection() {
        assert_eq!(open_variable("Bearer {{to"), Some((7, "to")));
        assert_eq!(open_variable("{{"), Some((0, "")));
        assert_eq!(open_variable("{{a}} b"), None);
        assert_eq!(open_variable("plain"), None);
    }

    #[test]
    fn variables_hide_secrets() {
        let v = variables([("token", "abc", true), ("baseUrl", "http://x", false)], "");
        assert_eq!(v[0].detail.as_deref(), Some("secret"));
        assert_eq!(v[1].detail.as_deref(), Some("http://x"));
        assert_eq!(variables([("token", "a", false)], "ok").len(), 1);
    }
}
