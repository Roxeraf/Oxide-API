//! The request model shared by the desktop app and (later) the CLI and MCP server.
//!
//! Everything here is plain data: no I/O, no UI types.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// An HTTP method. Standard methods are enumerated; anything else that is a
/// valid RFC 9110 token is kept verbatim as [`Method::Custom`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    Custom(String),
}

impl Method {
    pub const STANDARD: [Method; 7] = [
        Method::Get,
        Method::Post,
        Method::Put,
        Method::Patch,
        Method::Delete,
        Method::Head,
        Method::Options,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
            Method::Custom(m) => m,
        }
    }

    /// Parses a method name. Standard names are matched case-insensitively;
    /// custom names must be an RFC 9110 `token` and keep their case.
    pub fn parse(s: &str) -> Result<Self, InvalidMethod> {
        let s = s.trim();
        let standard = Self::STANDARD
            .iter()
            .find(|m| m.as_str().eq_ignore_ascii_case(s));
        if let Some(m) = standard {
            return Ok(m.clone());
        }
        if !s.is_empty() && s.bytes().all(is_tchar) {
            Ok(Method::Custom(s.to_string()))
        } else {
            Err(InvalidMethod(s.to_string()))
        }
    }

    /// Whether the method conventionally carries a request body.
    pub fn allows_body(&self) -> bool {
        !matches!(self, Method::Get | Method::Head | Method::Options)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Method> for String {
    fn from(m: Method) -> String {
        m.as_str().to_string()
    }
}

impl TryFrom<String> for Method {
    type Error = InvalidMethod;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Method::parse(&s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid HTTP method {0:?}: must be a token (letters, digits, !#$%&'*+-.^_`|~)")]
pub struct InvalidMethod(pub String);

/// RFC 9110 `tchar`.
fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// A name/value pair that can be switched off without being deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValue {
    pub name: String,
    pub value: String,
    #[serde(default = "enabled_default", skip_serializing_if = "is_true")]
    pub enabled: bool,
}

fn enabled_default() -> bool {
    true
}
fn is_true(b: &bool) -> bool {
    *b
}

impl KeyValue {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            enabled: true,
        }
    }
}

/// Request body. Raw variants carry their text; the content type is derived
/// from the variant unless the user set an explicit `Content-Type` header.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "content", rename_all = "snake_case")]
pub enum Body {
    #[default]
    None,
    Json(String),
    Xml(String),
    Text(String),
    FormUrlEncoded(Vec<KeyValue>),
    /// `multipart/form-data` with text fields. File parts come with collections.
    Multipart(Vec<KeyValue>),
}

impl Body {
    pub fn default_content_type(&self) -> Option<&'static str> {
        match self {
            Body::None | Body::Multipart(_) => None, // multipart sets its own boundary
            Body::Json(_) => Some("application/json"),
            Body::Xml(_) => Some("application/xml"),
            Body::Text(_) => Some("text/plain; charset=utf-8"),
            Body::FormUrlEncoded(_) => Some("application/x-www-form-urlencoded"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyLocation {
    #[default]
    Header,
    Query,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Auth {
    #[default]
    None,
    Basic {
        username: String,
        password: String,
    },
    Bearer {
        token: String,
    },
    ApiKey {
        name: String,
        value: String,
        #[serde(default)]
        location: ApiKeyLocation,
    },
}

/// Per-request transport settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestSettings {
    /// Total time allowed for the request including body download.
    #[serde(rename = "timeout_ms", with = "duration_ms")]
    pub timeout: Duration,
    pub follow_redirects: bool,
    pub max_redirects: u32,
    /// TLS certificate and hostname verification. Disabling it is an explicit
    /// user decision that the UI must surface with a warning.
    pub verify_tls: bool,
    /// Bodies larger than this are truncated (and flagged) rather than kept in memory.
    pub max_body_bytes: u64,
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            follow_redirects: true,
            max_redirects: 10,
            verify_tls: true,
            max_body_bytes: 256 * 1024 * 1024,
        }
    }
}

mod duration_ms {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_millis() as u64)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        Ok(Duration::from_millis(u64::deserialize(d)?))
    }
}

/// A request as the user edited it. String fields may contain `{{variables}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSpec {
    pub method: Method,
    pub url: String,
    /// Values for `:name` path variables in the URL (see
    /// [`crate::resolve::path_variable_names`]). Names without `:`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_vars: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<KeyValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<KeyValue>,
    #[serde(default)]
    pub auth: Auth,
    #[serde(default)]
    pub body: Body,
    #[serde(default)]
    pub settings: RequestSettings,
}

impl RequestSpec {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            path_vars: Vec::new(),
            query: Vec::new(),
            headers: Vec::new(),
            auth: Auth::None,
            body: Body::None,
            settings: RequestSettings::default(),
        }
    }
}

/// Parses a header block in the `Name: Value` per-line form used by the
/// headers editor. Empty lines are skipped; lines starting with `#` or `//`
/// are kept as disabled headers so they round-trip.
pub fn parse_header_lines(text: &str) -> Result<Vec<KeyValue>, HeaderLineError> {
    let mut out = Vec::new();
    for (ix, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (enabled, line) = match line.strip_prefix("//").or_else(|| line.strip_prefix('#')) {
            Some(rest) => (false, rest.trim()),
            None => (true, line),
        };
        let Some((name, value)) = line.split_once(':') else {
            return Err(HeaderLineError {
                line: ix + 1,
                reason: "expected `Name: Value`",
            });
        };
        let name = name.trim();
        if name.is_empty() || !name.bytes().all(is_tchar) {
            return Err(HeaderLineError {
                line: ix + 1,
                reason: "header name must be a token without spaces",
            });
        }
        out.push(KeyValue {
            name: name.to_string(),
            value: value.trim().to_string(),
            enabled,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("headers line {line}: {reason}")]
pub struct HeaderLineError {
    pub line: usize,
    pub reason: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_parsing() {
        assert_eq!(Method::parse("get").unwrap(), Method::Get);
        assert_eq!(Method::parse(" PATCH ").unwrap(), Method::Patch);
        assert_eq!(
            Method::parse("PROPFIND").unwrap(),
            Method::Custom("PROPFIND".into())
        );
        assert!(Method::parse("BAD METHOD").is_err());
        assert!(Method::parse("").is_err());
        assert!(Method::parse("GET\r\n").unwrap() == Method::Get); // trimmed
        assert!(Method::parse("A\nB").is_err());
    }

    #[test]
    fn header_lines() {
        let h = parse_header_lines("Accept: application/json\n\n# X-Off: 1\nX-Empty:\n").unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0], KeyValue::new("Accept", "application/json"));
        assert!(!h[1].enabled);
        assert_eq!(h[2].value, "");
        let err = parse_header_lines("Good: 1\nno colon here").unwrap_err();
        assert_eq!(err.line, 2);
        assert!(parse_header_lines("Bad Name: x").is_err());
    }

    #[test]
    fn spec_roundtrips_through_json() {
        let mut spec = RequestSpec::new(Method::Custom("PURGE".into()), "{{base}}/x");
        spec.body = Body::Json("{}".into());
        spec.auth = Auth::Bearer {
            token: "{{token}}".into(),
        };
        let s = serde_json::to_string(&spec).unwrap();
        let back: RequestSpec = serde_json::from_str(&s).unwrap();
        assert_eq!(spec, back);
    }
}
