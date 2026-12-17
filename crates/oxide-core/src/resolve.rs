//! Turns an edited [`RequestSpec`] into a concrete, validated request.
//!
//! All variable substitution and URL validation happens here, before any
//! network activity, so that failures in this phase can be reported as
//! "URL validation" rather than as network errors.

use std::collections::BTreeSet;
use std::ops::Range;

use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use url::Url;

use crate::model::{
    ApiKeyLocation, Auth, Body, ClientAuthentication, KeyValue, Method, OAuth2, OAuth2Grant,
    RequestSettings, RequestSpec, TokenPlacement,
};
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
    Multipart(Vec<ResolvedPart>),
    /// A file whose bytes are the body; read by the engine when sending.
    File {
        path: std::path::PathBuf,
        content_type: Option<&'static str>,
    },
}

/// A resolved `multipart/form-data` part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedPart {
    Text {
        name: String,
        value: String,
        content_type: String,
    },
    /// Read by the engine when sending.
    File {
        name: String,
        path: std::path::PathBuf,
        content_type: String,
    },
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
    #[error("OAuth 2.0: {0}")]
    OAuth2(String),
    #[error("no OAuth 2.0 access token: it is fetched before the request is sent")]
    MissingToken,
    #[error("file path for the {0} is empty")]
    EmptyFilePath(String),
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

/// Byte ranges of Postman `:name` and OpenAPI `{name}` path variables.
fn path_variable_spans(url: &str) -> Vec<(Range<usize>, &str)> {
    let path_end = query_start(url);
    let prefix = &url[..path_end];
    let authority = prefix
        .find("://")
        .filter(|index| !prefix[..*index].contains('/'));
    let mut i = match authority {
        Some(index) => {
            let start = index + 3;
            match prefix[start..].find('/') {
                Some(offset) => start + offset + 1,
                None => return Vec::new(),
            }
        }
        None => 0,
    };
    let bytes = prefix.as_bytes();
    let mut out = Vec::new();
    while i < bytes.len() {
        let marker = bytes[i];
        if marker == b'{' && bytes.get(i + 1) == Some(&b'{') {
            match prefix[i + 2..].find("}}") {
                Some(end) => {
                    i += end + 4;
                    continue;
                }
                None => break,
            }
        }
        let colon = marker == b':' && i > 0 && bytes[i - 1] == b'/';
        let brace = marker == b'{';
        if (colon || brace)
            && bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            let start = i + 1;
            let mut end = start + 1;
            while bytes
                .get(end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'-'))
            {
                end += 1;
            }
            if colon || bytes.get(end) == Some(&b'}') {
                let next = if brace { end + 1 } else { end };
                out.push((i..next, &prefix[start..end]));
                i = next;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Names of the path variables in `url`, in order, without duplicates.
pub fn path_variable_names(url: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (_, name) in path_variable_spans(url) {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// Replaces each path placeholder with `value_of(name)`, inserted as returned; names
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

/// Resolves a request. OAuth 2.0 auth needs a token: use [`resolve_with_token`].
/// `Inherit` auth is sent without auth; resolve inheritance first with
/// [`crate::collection::Collection::effective_auth`].
pub fn resolve(spec: &RequestSpec, vars: &Variables) -> Result<ResolvedRequest, ResolveError> {
    resolve_with_token(spec, vars, None)
}

/// Resolves the URL editor and path/query fields for a safe UI preview.
pub fn preview_url(
    url: &str,
    path_vars: &[KeyValue],
    query: &[KeyValue],
    vars: &Variables,
) -> Result<String, ResolveError> {
    let spec = RequestSpec {
        path_vars: path_vars.to_vec(),
        query: query.to_vec(),
        ..RequestSpec::new(crate::Method::Get, url)
    };
    let resolved = resolve(&spec, vars)?;
    if resolved.path_sensitive {
        return Ok("Protected URL · secret variable in host or path".to_owned());
    }
    let mut url = resolved.url;
    let _ = url.set_password(None);
    let _ = url.set_username("");
    if resolved.url_sensitive
        || url
            .query_pairs()
            .any(|(name, _)| crate::secrets::is_sensitive_query_name(&name))
    {
        url.set_query(None);
        url.set_fragment(None);
        return Ok(format!("{url}?<redacted>"));
    }
    Ok(url.into())
}

/// Like [`resolve`], with the access token for OAuth 2.0 auth.
pub fn resolve_with_token(
    spec: &RequestSpec,
    vars: &Variables,
    token: Option<&str>,
) -> Result<ResolvedRequest, ResolveError> {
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
        Auth::None | Auth::Inherit => {}
        Auth::OAuth2(o) => {
            let token = token.ok_or(ResolveError::MissingToken)?.to_string();
            match o.add_token_to {
                TokenPlacement::Header => {
                    let prefix = o.header_prefix.trim();
                    headers.push(ResolvedHeader {
                        name: "Authorization".into(),
                        value: if prefix.is_empty() {
                            token
                        } else {
                            format!("{prefix} {token}")
                        },
                        sensitive: true,
                    });
                }
                TokenPlacement::Query => auth_query = Some(("access_token".to_string(), token)),
            }
        }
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
        Body::Multipart(fields) => ResolvedBody::Multipart(
            fields
                .iter()
                .filter(|f| f.enabled)
                .map(|f| {
                    let name = r.sub(&f.name).0;
                    let value = r.sub(&f.value).0;
                    let content_type = r.sub(&f.content_type).0.trim().to_owned();
                    if f.file {
                        ResolvedPart::File {
                            name,
                            path: value.trim().into(),
                            content_type,
                        }
                    } else {
                        ResolvedPart::Text {
                            name,
                            value,
                            content_type,
                        }
                    }
                })
                .collect(),
        ),
        Body::Binary(path) => ResolvedBody::File {
            path: r.sub(path).0.trim().into(),
            content_type: spec.body.default_content_type(),
        },
    };
    let empty_file = match &body {
        ResolvedBody::File { path, .. } if path.as_os_str().is_empty() => {
            Some("binary body".to_string())
        }
        ResolvedBody::Multipart(parts) => parts.iter().find_map(|p| match p {
            ResolvedPart::File { name, path, .. } if path.as_os_str().is_empty() => {
                Some(format!("form field \"{name}\""))
            }
            _ => None,
        }),
        _ => None,
    };

    if !r.missing.is_empty() {
        return Err(UnresolvedVariables(r.missing).into());
    }
    if !empty_path_vars.is_empty() {
        return Err(ResolveError::MissingPathVariables(empty_path_vars));
    }
    if let Some(what) = empty_file {
        return Err(ResolveError::EmptyFilePath(what));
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
        ResolvedBody::File { path, .. } if has_content_type => ResolvedBody::File {
            path,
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

/// OAuth 2.0 settings with variables substituted: what the token request is made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOAuth2 {
    pub grant: OAuth2Grant,
    pub token_url: Url,
    pub authorization_url: Option<Url>,
    pub redirect_url: Option<Url>,
    pub client_id: String,
    pub client_secret: String,
    pub username: String,
    pub password: String,
    pub scope: String,
    pub client_authentication: ClientAuthentication,
    pub extra_params: Vec<(String, String)>,
}

impl ResolvedOAuth2 {
    /// Identifies a token: requests with the same settings share one.
    /// Secrets are hashed, never kept in the key as text.
    pub fn cache_key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            &self.client_secret,
            &self.password,
            &self.extra_params,
            &self.authorization_url,
            &self.redirect_url,
            self.client_authentication,
        )
            .hash(&mut h);
        format!(
            "{:?}|{}|{}|{}|{}|{:x}",
            self.grant,
            self.token_url,
            self.client_id,
            self.username,
            self.scope,
            h.finish()
        )
    }

    /// The form fields and the `Authorization` header (if any) of the token request.
    pub fn token_request(&self) -> (Vec<(String, String)>, Option<String>) {
        let mut form = vec![(
            "grant_type".to_string(),
            match self.grant {
                OAuth2Grant::ClientCredentials => "client_credentials",
                OAuth2Grant::Password => "password",
                OAuth2Grant::AuthorizationCodePkce => "authorization_code",
            }
            .to_string(),
        )];
        if self.grant == OAuth2Grant::Password {
            form.push(("username".into(), self.username.clone()));
            form.push(("password".into(), self.password.clone()));
        }
        if !self.scope.trim().is_empty() {
            form.push(("scope".into(), self.scope.clone()));
        }
        let mut header = None;
        match self.client_authentication {
            ClientAuthentication::BasicHeader => {
                if !self.client_id.is_empty() || !self.client_secret.is_empty() {
                    header = Some(format!(
                        "Basic {}",
                        base64_encode(
                            format!(
                                "{}:{}",
                                form_encode(&self.client_id),
                                form_encode(&self.client_secret)
                            )
                            .as_bytes()
                        )
                    ));
                }
            }
            ClientAuthentication::Body => {
                if !self.client_id.is_empty() {
                    form.push(("client_id".into(), self.client_id.clone()));
                }
                if !self.client_secret.is_empty() {
                    form.push(("client_secret".into(), self.client_secret.clone()));
                }
            }
        }
        form.extend(self.extra_params.iter().cloned());
        (form, header)
    }
}

/// `application/x-www-form-urlencoded` encoding of one value (RFC 6749 2.3.1
/// requires it for client credentials in the Basic header).
fn form_encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// Substitutes variables in OAuth 2.0 settings and checks what the token request needs.
pub fn resolve_oauth2(o: &OAuth2, vars: &Variables) -> Result<ResolvedOAuth2, ResolveError> {
    let mut r = Resolver {
        vars,
        missing: BTreeSet::new(),
    };
    let token_url = r.sub(&o.token_url).0;
    let client_id = r.sub(&o.client_id).0;
    let (authorization, redirect) = if o.grant == OAuth2Grant::AuthorizationCodePkce {
        (r.sub(&o.authorization_url).0, r.sub(&o.redirect_url).0)
    } else {
        (String::new(), String::new())
    };
    let client_secret = r.sub(&o.client_secret).0;
    let (username, password) = if o.grant == OAuth2Grant::Password {
        (r.sub(&o.username).0, r.sub(&o.password).0)
    } else {
        (String::new(), String::new())
    };
    let scope = r.sub(&o.scope).0;
    let extra_params = r
        .pairs(&o.extra_params)
        .into_iter()
        .map(|(n, v, _)| (n, v))
        .collect();
    if !r.missing.is_empty() {
        return Err(UnresolvedVariables(r.missing).into());
    }
    if token_url.trim().is_empty() {
        return Err(ResolveError::OAuth2("the token URL is empty".into()));
    }
    let token_url =
        parse_url(&token_url).map_err(|e| ResolveError::OAuth2(format!("token URL: {e}")))?;
    if o.grant == OAuth2Grant::Password && username.trim().is_empty() {
        return Err(ResolveError::OAuth2(
            "the password grant needs a username".into(),
        ));
    }
    let (authorization_url, redirect_url) = if o.grant == OAuth2Grant::AuthorizationCodePkce {
        if client_id.trim().is_empty() {
            return Err(ResolveError::OAuth2("Enter a client ID.".into()));
        }
        let auth = parse_url(&authorization)
            .map_err(|_| ResolveError::OAuth2("Enter a valid authorization URL.".into()))?;
        for url in [&auth, &token_url] {
            let loopback = matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
                || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback());
            if url.scheme() != "https" && !loopback {
                return Err(ResolveError::OAuth2(
                    "Browser login requires HTTPS endpoints.".into(),
                ));
            }
        }
        let fallback = "http://127.0.0.1:8789/oauth/callback";
        let redirect = parse_url(if redirect.is_empty() {
            fallback
        } else {
            &redirect
        })
        .map_err(|_| ResolveError::OAuth2("Enter a loopback redirect URL.".into()))?;
        if redirect.scheme() != "http"
            || redirect.host_str() != Some("127.0.0.1")
            || redirect.port().is_none_or(|port| port == 0)
            || redirect.query().is_some()
            || redirect.fragment().is_some()
            || !redirect.username().is_empty()
            || redirect.password().is_some()
        {
            return Err(ResolveError::OAuth2(
                "Use an http://127.0.0.1 callback with an explicit port and path.".into(),
            ));
        }
        (Some(auth), Some(redirect))
    } else {
        (None, None)
    };
    Ok(ResolvedOAuth2 {
        grant: o.grant,
        token_url,
        authorization_url,
        redirect_url,
        client_id,
        client_secret,
        username,
        password,
        scope,
        client_authentication: o.client_authentication,
        extra_params,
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
    fn previews_both_path_styles_and_masks_secret_values() {
        let vars = env();
        let template = "{{base_url}}/orders/{id}/files/:name?literal={ignored}";
        assert_eq!(path_variable_names(template), ["id", "name"]);
        assert!(path_variable_names("https://{host}/").is_empty());

        let url = preview_url(
            "{{base_url}}/orders/{id}/files/:name",
            &[
                KeyValue::new("id", "A/B"),
                KeyValue::new("name", "invoice 1"),
            ],
            &[KeyValue::new("format", "pdf")],
            &vars,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://api.example.com/orders/A%2FB/files/invoice%201?format=pdf"
        );

        let url = preview_url(
            "{{base_url}}/orders/:id",
            &[KeyValue::new("id", "{{token}}")],
            &[],
            &vars,
        )
        .unwrap();
        assert_eq!(url, "Protected URL · secret variable in host or path");
        let url = preview_url(
            "{{base_url}}/orders?token=something-secret",
            &[],
            &[],
            &vars,
        )
        .unwrap();
        assert_eq!(url, "https://api.example.com/orders?<redacted>");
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
    fn oauth2_token_is_added_and_required() {
        let mut spec = RequestSpec::new(Method::Get, "https://api.test/items");
        spec.auth = Auth::OAuth2(OAuth2::default());
        assert_eq!(
            resolve(&spec, &env()).unwrap_err(),
            ResolveError::MissingToken
        );
        let r = resolve_with_token(&spec, &env(), Some("tok")).unwrap();
        assert_eq!(r.header("authorization"), Some("Bearer tok"));
        assert!(
            r.headers
                .iter()
                .all(|h| h.name != "Authorization" || h.sensitive)
        );
        if let Auth::OAuth2(o) = &mut spec.auth {
            o.add_token_to = TokenPlacement::Query;
        }
        let r = resolve_with_token(&spec, &env(), Some("tok")).unwrap();
        assert_eq!(r.url.query(), Some("access_token=tok"));
        assert!(r.url_sensitive);
        spec.auth = Auth::Inherit;
        assert!(
            resolve(&spec, &env())
                .unwrap()
                .header("authorization")
                .is_none()
        );
    }

    #[test]
    fn oauth2_settings_resolve_to_a_token_request() {
        let mut vars = env();
        vars.set("user", "max");
        vars.set_secret("pw", "p&w");
        let o = OAuth2 {
            grant: OAuth2Grant::Password,
            token_url: "{{base_url}}/auth/login/".into(),
            client_id: "my app".into(),
            username: "{{user}}".into(),
            password: "{{pw}}".into(),
            scope: "read".into(),
            extra_params: vec![KeyValue::new("client", "{{user}}")],
            ..OAuth2::default()
        };
        let r = resolve_oauth2(&o, &vars).unwrap();
        assert_eq!(r.token_url.as_str(), "https://api.example.com/auth/login/");
        let (form, header) = r.token_request();
        assert_eq!(
            form,
            vec![
                ("grant_type".to_string(), "password".to_string()),
                ("username".to_string(), "max".to_string()),
                ("password".to_string(), "p&w".to_string()),
                ("scope".to_string(), "read".to_string()),
                ("client".to_string(), "max".to_string()),
            ]
        );
        assert_eq!(
            header.unwrap(),
            format!("Basic {}", base64_encode(b"my+app:"))
        );
        let in_body = ResolvedOAuth2 {
            client_authentication: ClientAuthentication::Body,
            client_secret: "s".into(),
            ..r.clone()
        };
        let (form, header) = in_body.token_request();
        assert!(header.is_none());
        assert!(form.contains(&("client_id".to_string(), "my app".to_string())));
        assert!(form.contains(&("client_secret".to_string(), "s".to_string())));
        assert_ne!(r.cache_key(), in_body.cache_key());
        assert!(!r.cache_key().contains("p&w"), "secrets are hashed");

        let mut bad = o.clone();
        bad.password = "{{nope}}".into();
        assert!(matches!(
            resolve_oauth2(&bad, &vars),
            Err(ResolveError::Unresolved(_))
        ));
        bad = o.clone();
        bad.token_url = " ".into();
        assert!(matches!(
            resolve_oauth2(&bad, &vars),
            Err(ResolveError::OAuth2(_))
        ));
        bad = o;
        bad.username.clear();
        assert!(matches!(
            resolve_oauth2(&bad, &vars),
            Err(ResolveError::OAuth2(_))
        ));
    }

    #[test]
    fn file_bodies_resolve_to_paths() {
        use crate::model::FormField;
        let mut vars = env();
        vars.set("dir", "/data");
        let mut spec = RequestSpec::new(Method::Post, "https://api.test/upload");
        spec.body = Body::Binary("{{dir}}/a.jpg".into());
        let r = resolve(&spec, &vars).unwrap();
        assert_eq!(
            r.body,
            ResolvedBody::File {
                path: "/data/a.jpg".into(),
                content_type: Some("application/octet-stream")
            }
        );
        spec.body = Body::Multipart(vec![
            FormField::text("note", "hi"),
            FormField::file("image", "{{dir}}/b.png"),
        ]);
        let ResolvedBody::Multipart(parts) = resolve(&spec, &vars).unwrap().body else {
            panic!()
        };
        assert_eq!(
            parts[1],
            ResolvedPart::File {
                name: "image".into(),
                path: "/data/b.png".into(),
                content_type: String::new()
            }
        );
        spec.body = Body::Binary(" ".into());
        assert!(matches!(
            resolve(&spec, &vars),
            Err(ResolveError::EmptyFilePath(_))
        ));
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
