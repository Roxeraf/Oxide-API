//! Turns an edited [`RequestSpec`] into a concrete, validated request.
//!
//! All variable substitution and URL validation happens here, before any
//! network activity, so that failures in this phase can be reported as
//! "URL validation" rather than as network errors.

use std::collections::BTreeSet;
use std::ops::Range;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use url::Url;

use crate::model::{ApiKeyLocation, Auth, Body, KeyValue, Method, RequestSettings, RequestSpec};
use crate::vars::{UnresolvedVariables, Variables};

/// Header names that are always treated as sensitive, independent of their value.
const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
];

pub fn is_sensitive_header_name(name: &str) -> bool {
    SENSITIVE_HEADERS
        .iter()
        .any(|h| h.eq_ignore_ascii_case(name))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedHeader {
    pub name: String,
    pub value: String,
    /// Value must be redacted in history, logs and exports.
    pub sensitive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedBody {
    None,
    Bytes {
        content: Vec<u8>,
        content_type: Option<&'static str>,
    },
    Multipart(Vec<(String, String)>),
}

/// A fully substituted request ready to be executed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub method: Method,
    pub url: Url,
    /// True if the URL (including query) contains secret values.
    pub url_sensitive: bool,
    /// True if the part before the query (host, path) contains secret values.
    pub path_sensitive: bool,
    pub headers: Vec<ResolvedHeader>,
    pub body: ResolvedBody,
    pub settings: RequestSettings,
}

impl ResolvedRequest {
    /// URL suitable for display in history and logs (secret query values redacted).
    pub fn display_url(&self) -> String {
        if !self.url_sensitive {
            return self.url.to_string();
        }
        redact_url(&self.url, self.path_sensitive)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("{0}")]
    Unresolved(#[from] UnresolvedVariables),
    #[error("URL is empty")]
    EmptyUrl,
    #[error("invalid URL {url:?}: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("unsupported URL scheme {0:?}: only http and https are supported")]
    UnsupportedScheme(String),
    #[error("invalid header {name:?}: {reason}")]
    InvalidHeader { name: String, reason: &'static str },
    #[error("path variable(s) without a value: {}", .0.iter().map(|n| format!(":{n}")).collect::<Vec<_>>().join(", "))]
    MissingPathVariables(Vec<String>),
}

/// A URL with its query (and, if `path` is set, its path) replaced by
/// `<redacted>`, and without password or fragment: for history, logs and
/// redirect chains of requests that carry secrets in the URL.
pub fn redact_url(url: &Url, path: bool) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    let _ = u.set_password(None);
    if path {
        u.set_path("");
        format!("{u}<redacted>")
    } else {
        format!("{u}?<redacted>")
    }
}

/// Byte offset where the query or fragment starts (outside `{{...}}`).
fn query_start(url: &str) -> usize {
    let b = url.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => match url[i + 2..].find("}}") {
                Some(end) => i += end + 4,
                None => return url.len(),
            },
            b'?' | b'#' => return i,
            _ => i += 1,
        }
    }
    url.len()
}

/// Characters encoded in a path variable value: everything that would change
/// the URL's structure (`/`, `?`, `#`) or is not allowed in a path. `%` is
/// kept, so an already encoded value is sent as typed.
const PATH_VALUE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}')
    .add(b'/')
    .add(b'\\')
    .add(b'^')
    .add(b'|');

/// Byte ranges of `:name` path variables (the range includes the `:`).
///
/// A path variable starts with `:` right after `/`, then a letter or `_`,
/// then letters, digits, `_` or `-`. `{{...}}` references, the query and the
/// fragment are not scanned, so `host:8080`, `http://` and `?t=12:30` are
/// never taken for one.
fn path_variable_spans(url: &str) -> Vec<(Range<usize>, &str)> {
    let b = url.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => match url[i + 2..].find("}}") {
                Some(end) => i += end + 4,
                None => break,
            },
            b'?' | b'#' => break,
            b':' if i > 0 && b[i - 1] == b'/' => {
                let start = i;
                let mut j = i + 1;
                if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'_') {
                    while j < b.len()
                        && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'-')
                    {
                        j += 1;
                    }
                    out.push((start..j, &url[start + 1..j]));
                }
                i = j.max(i + 1);
            }
            _ => i += 1,
        }
    }
    out
}

/// Names of the `:name` path variables in `url`, in order, without duplicates.
pub fn path_variable_names(url: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, name) in path_variable_spans(url) {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Replaces each `:name` with `value_of(name)`, inserted as returned; names
/// for which it returns `None` are left as they are.
pub fn replace_path_variables(
    url: &str,
    mut value_of: impl FnMut(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(url.len());
    let mut last = 0;
    for (range, name) in path_variable_spans(url) {
        if let Some(value) = value_of(name) {
            out.push_str(&url[last..range.start]);
            out.push_str(&value);
            last = range.end;
        }
    }
    out.push_str(&url[last..]);
    out
}

/// Collects missing variables across all fields so the user sees every
/// problem at once, not one per attempt.
struct Resolver<'a> {
    vars: &'a Variables,
    missing: BTreeSet<String>,
}

impl Resolver<'_> {
    fn sub(&mut self, text: &str) -> (String, bool) {
        match self.vars.substitute(text) {
            Ok(s) => (s.text, s.contains_secret),
            Err(UnresolvedVariables(names)) => {
                self.missing.extend(names);
                (String::new(), false)
            }
        }
    }

    fn pairs(&mut self, kvs: &[KeyValue]) -> Vec<(String, String, bool)> {
        kvs.iter()
            .filter(|kv| kv.enabled)
            .map(|kv| {
                let (n, s1) = self.sub(&kv.name);
                let (v, s2) = self.sub(&kv.value);
                (n, v, s1 || s2)
            })
            .collect()
    }
}

pub fn resolve(spec: &RequestSpec, vars: &Variables) -> Result<ResolvedRequest, ResolveError> {
    let mut r = Resolver {
        vars,
        missing: BTreeSet::new(),
    };

    // Path variables first: their values are substituted on their own and
    // encoded, so the URL text around them is substituted exactly once.
    let mut path_sensitive = false;
    let mut empty_path_vars = Vec::new();
    let url_template = replace_path_variables(spec.url.trim(), |name| {
        let kv = spec.path_vars.iter().find(|kv| kv.name == name);
        match kv.filter(|kv| !kv.value.trim().is_empty()) {
            Some(kv) => {
                let (value, secret) = r.sub(&kv.value);
                path_sensitive |= secret;
                Some(utf8_percent_encode(&value, PATH_VALUE).to_string())
            }
            None => {
                if !empty_path_vars.iter().any(|n| n == name) {
                    empty_path_vars.push(name.to_string());
                }
                None
            }
        }
    });
    let (before_query, after_query) = url_template.split_at(query_start(&url_template));
    let (mut raw_url, secret_path) = r.sub(before_query);
    let (raw_query, secret_query) = r.sub(after_query);
    raw_url.push_str(&raw_query);
    path_sensitive |= secret_path;
    let mut url_sensitive = path_sensitive || secret_query;
    let query = r.pairs(&spec.query);
    let mut headers: Vec<ResolvedHeader> = r
        .pairs(&spec.headers)
        .into_iter()
        .map(|(name, value, secret)| ResolvedHeader {
            sensitive: secret || is_sensitive_header_name(&name),
            name,
            value,
        })
        .collect();

    let mut auth_query = None;
    match &spec.auth {
        Auth::None => {}
        Auth::Basic { username, password } => {
            let (u, _) = r.sub(username);
            let (p, _) = r.sub(password);
            headers.push(ResolvedHeader {
                name: "Authorization".into(),
                value: format!("Basic {}", base64_encode(format!("{u}:{p}").as_bytes())),
                sensitive: true,
            });
        }
        Auth::Bearer { token } => {
            let (t, _) = r.sub(token);
            headers.push(ResolvedHeader {
                name: "Authorization".into(),
                value: format!("Bearer {t}"),
                sensitive: true,
            });
        }
        Auth::ApiKey {
            name,
            value,
            location,
        } => {
            let (n, _) = r.sub(name);
            let (v, _) = r.sub(value);
            match location {
                ApiKeyLocation::Header => headers.push(ResolvedHeader {
                    name: n,
                    value: v,
                    sensitive: true,
                }),
                ApiKeyLocation::Query => auth_query = Some((n, v)),
            }
        }
    }

    let body = match &spec.body {
        Body::None => ResolvedBody::None,
        Body::Json(t) | Body::Xml(t) | Body::Text(t) => ResolvedBody::Bytes {
            content: r.sub(t).0.into_bytes(),
            content_type: spec.body.default_content_type(),
        },
        Body::FormUrlEncoded(kvs) => {
            let pairs = r.pairs(kvs);
            let encoded = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs.iter().map(|(n, v, _)| (n, v)))
                .finish();
            ResolvedBody::Bytes {
                content: encoded.into_bytes(),
                content_type: spec.body.default_content_type(),
            }
        }
        Body::Multipart(kvs) => {
            ResolvedBody::Multipart(r.pairs(kvs).into_iter().map(|(n, v, _)| (n, v)).collect())
        }
    };

    if !r.missing.is_empty() {
        return Err(UnresolvedVariables(r.missing).into());
    }
    if !empty_path_vars.is_empty() {
        return Err(ResolveError::MissingPathVariables(empty_path_vars));
    }

    let mut url = parse_url(&raw_url)?;
    if !query.is_empty() || auth_query.is_some() {
        let mut qp = url.query_pairs_mut();
        for (n, v, secret) in &query {
            qp.append_pair(n, v);
            url_sensitive |= secret;
        }
        if let Some((n, v)) = &auth_query {
            qp.append_pair(n, v);
            url_sensitive = true;
        }
    }
    if url.password().is_some() {
        url_sensitive = true;
    }

    for h in &headers {
        validate_header(h)?;
    }

    // Apply the body's default content type only if the user did not set one.
    let has_content_type = headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("content-type"));
    let body = match body {
        ResolvedBody::Bytes { content, .. } if has_content_type => ResolvedBody::Bytes {
            content,
            content_type: None,
        },
        other => other,
    };

    Ok(ResolvedRequest {
        method: spec.method.clone(),
        url,
        url_sensitive,
        path_sensitive,
        headers,
        body,
        settings: spec.settings.clone(),
    })
}

/// Parses user input as an HTTP(S) URL. A missing scheme defaults to `http://`
/// for local hosts and `https://` otherwise, mirroring what users type.
pub fn parse_url(input: &str) -> Result<Url, ResolveError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(ResolveError::EmptyUrl);
    }
    let candidate = if input.contains("://") {
        input.to_string()
    } else {
        let host = input.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        let local = host.starts_with("localhost")
            || host.starts_with("127.")
            || host.starts_with("[::1]")
            || host.starts_with("0.0.0.0");
        format!("{}://{input}", if local { "http" } else { "https" })
    };
    let url = Url::parse(&candidate).map_err(|e| ResolveError::InvalidUrl {
        url: input.to_string(),
        reason: e.to_string(),
    })?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(ResolveError::UnsupportedScheme(other.to_string())),
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(ResolveError::InvalidUrl {
            url: input.to_string(),
            reason: "missing host".into(),
        });
    }
    Ok(url)
}

fn validate_header(h: &ResolvedHeader) -> Result<(), ResolveError> {
    let bad_name = h.name.is_empty()
        || !h
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if bad_name {
        return Err(ResolveError::InvalidHeader {
            name: h.name.clone(),
            reason: "name must be a token without spaces or separators",
        });
    }
    if h.value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(ResolveError::InvalidHeader {
            name: h.name.clone(),
            reason: "value must not contain line breaks or NUL",
        });
    }
    Ok(())
}

fn base64_encode(input: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Variables {
        let mut v = Variables::new();
        v.set("base_url", "https://api.example.com")
            .set_secret("token", "tok")
            .set_secret("key", "k1");
        v
    }

    #[test]
    fn base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"user:pass"), "dXNlcjpwYXNz");
    }

    #[test]
    fn url_defaults() {
        assert_eq!(
            parse_url("example.com/x").unwrap().as_str(),
            "https://example.com/x"
        );
        assert_eq!(
            parse_url("localhost:8080/a").unwrap().as_str(),
            "http://localhost:8080/a"
        );
        assert_eq!(
            parse_url("127.0.0.1").unwrap().as_str(),
            "http://127.0.0.1/"
        );
        assert!(matches!(parse_url("  "), Err(ResolveError::EmptyUrl)));
        assert!(matches!(
            parse_url("ftp://x.org"),
            Err(ResolveError::UnsupportedScheme(_))
        ));
        assert!(matches!(
            parse_url("http://"),
            Err(ResolveError::InvalidUrl { .. })
        ));
        assert!(matches!(
            parse_url("https://exa mple.com"),
            Err(ResolveError::InvalidUrl { .. })
        ));
    }

    #[test]
    fn resolves_full_request() {
        let mut spec = RequestSpec::new(Method::Post, "{{base_url}}/api/orders");
        spec.query.push(KeyValue::new("page", "2"));
        spec.headers
            .push(KeyValue::new("Accept", "application/json"));
        spec.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        spec.body = Body::Json(r#"{"a":1}"#.into());
        let r = resolve(&spec, &env()).unwrap();
        assert_eq!(r.url.as_str(), "https://api.example.com/api/orders?page=2");
        assert!(!r.url_sensitive);
        assert_eq!(r.header("authorization"), Some("Bearer tok"));
        assert!(
            r.headers
                .iter()
                .find(|h| h.name == "Authorization")
                .unwrap()
                .sensitive
        );
        assert!(!r.headers[0].sensitive);
        assert_eq!(
            r.body,
            ResolvedBody::Bytes {
                content: br#"{"a":1}"#.to_vec(),
                content_type: Some("application/json")
            }
        );
    }

    #[test]
    fn explicit_content_type_wins() {
        let mut spec = RequestSpec::new(Method::Post, "http://localhost");
        spec.headers
            .push(KeyValue::new("Content-Type", "application/vnd.x+json"));
        spec.body = Body::Json("{}".into());
        let r = resolve(&spec, &Variables::new()).unwrap();
        assert!(matches!(
            r.body,
            ResolvedBody::Bytes {
                content_type: None,
                ..
            }
        ));
    }

    #[test]
    fn path_variable_names_skip_host_port_query_and_references() {
        assert_eq!(
            path_variable_names("http://localhost:8080/users/:id/files/:file_id?at=12:30#:x"),
            vec!["id", "file_id"]
        );
        assert_eq!(
            path_variable_names("{{base_url:x}}/a/:a/:a/:1/:-/b:c/:snake_case-x.json"),
            vec!["a", "snake_case-x"]
        );
        assert_eq!(
            path_variable_names("https://[::1]:443/"),
            Vec::<String>::new()
        );
        assert_eq!(
            path_variable_names("/{{unterminated/:id"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn path_variables_are_substituted_and_encoded() {
        let mut spec = RequestSpec::new(Method::Get, "{{base_url}}/users/:id/files/:name?v=:id");
        spec.path_vars = vec![
            KeyValue::new("id", "4{{suffix}}"),
            KeyValue::new("name", "a b/c?d%20{x}"),
        ];
        let mut vars = env();
        vars.set("suffix", "2");
        let r = resolve(&spec, &vars).unwrap();
        assert_eq!(
            r.url.as_str(),
            "https://api.example.com/users/42/files/a%20b%2Fc%3Fd%20%7Bx%7D?v=:id"
        );
        assert!(!r.url_sensitive);
    }

    #[test]
    fn path_variables_without_value_are_reported() {
        let mut spec = RequestSpec::new(Method::Get, "https://a.test/:org/:repo/:org");
        spec.path_vars = vec![KeyValue::new("org", "  ")];
        let err = resolve(&spec, &Variables::new()).unwrap_err();
        assert_eq!(
            err,
            ResolveError::MissingPathVariables(vec!["org".into(), "repo".into()])
        );
        assert_eq!(
            err.to_string(),
            "path variable(s) without a value: :org, :repo"
        );
    }

    #[test]
    fn secrets_in_the_path_redact_the_path() {
        let mut spec = RequestSpec::new(Method::Get, "{{base_url}}/hooks/:token/run?x=1");
        spec.path_vars = vec![KeyValue::new("token", "{{token}}")];
        let r = resolve(&spec, &env()).unwrap();
        assert_eq!(r.url.path(), "/hooks/tok/run");
        assert!(r.url_sensitive && r.path_sensitive);
        assert_eq!(r.display_url(), "https://api.example.com/<redacted>");

        // A secret in the query only keeps the path visible.
        let spec = RequestSpec::new(Method::Get, "{{base_url}}/x?t={{token}}");
        let r = resolve(&spec, &env()).unwrap();
        assert!(r.url_sensitive && !r.path_sensitive);
        assert_eq!(r.display_url(), "https://api.example.com/x?<redacted>");

        // A secret directly in the URL path text.
        let spec = RequestSpec::new(Method::Get, "{{base_url}}/t/{{token}}");
        let r = resolve(&spec, &env()).unwrap();
        assert_eq!(r.display_url(), "https://api.example.com/<redacted>");
    }

    #[test]
    fn api_key_in_query_marks_url_sensitive() {
        let mut spec = RequestSpec::new(Method::Get, "{{base_url}}/x");
        spec.auth = Auth::ApiKey {
            name: "api_key".into(),
            value: "{{key}}".into(),
            location: ApiKeyLocation::Query,
        };
        let r = resolve(&spec, &env()).unwrap();
        assert_eq!(r.url.query(), Some("api_key=k1"));
        assert!(r.url_sensitive);
        assert_eq!(r.display_url(), "https://api.example.com/x?<redacted>");
    }

    #[test]
    fn collects_all_missing_variables() {
        let mut spec = RequestSpec::new(Method::Get, "{{host}}/x");
        spec.headers.push(KeyValue::new("X-A", "{{a}}"));
        spec.auth = Auth::Bearer {
            token: "{{tok2}}".into(),
        };
        let err = resolve(&spec, &env()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "unresolved variables: {{a}}, {{host}}, {{tok2}}"
        );
    }

    #[test]
    fn rejects_header_injection() {
        let mut v = Variables::new();
        v.set("evil", "x\r\nX-Injected: 1");
        let mut spec = RequestSpec::new(Method::Get, "http://localhost");
        spec.headers.push(KeyValue::new("X-A", "{{evil}}"));
        assert!(matches!(
            resolve(&spec, &v),
            Err(ResolveError::InvalidHeader { .. })
        ));
    }

    #[test]
    fn disabled_entries_are_skipped() {
        let mut spec = RequestSpec::new(Method::Get, "http://localhost");
        let mut h = KeyValue::new("X-Off", "{{undefined}}");
        h.enabled = false;
        spec.headers.push(h);
        assert!(
            resolve(&spec, &Variables::new())
                .unwrap()
                .headers
                .is_empty()
        );
    }

    #[test]
    fn form_body_is_encoded() {
        let mut spec = RequestSpec::new(Method::Post, "http://localhost");
        spec.body = Body::FormUrlEncoded(vec![KeyValue::new("a b", "c&d")]);
        let r = resolve(&spec, &Variables::new()).unwrap();
        assert_eq!(
            r.body,
            ResolvedBody::Bytes {
                content: b"a+b=c%26d".to_vec(),
                content_type: Some("application/x-www-form-urlencoded")
            }
        );
    }
}
