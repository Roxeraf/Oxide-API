use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oxide_core::{Method, RequestSpec, ResolvedRequest, Variables};
use tokio::time::Instant as TokioInstant;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::error::{FailureKind, HttpError, Phase, classify};
use crate::files::{self, SendBody, SendPart};
use crate::probe::{self, ConnectTimingLayer, Observed, Recorder, TimedResolver};

/// Engine-wide settings (per-request settings live in [`oxide_core::RequestSettings`]).
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Honor HTTP_PROXY / HTTPS_PROXY / NO_PROXY and OS proxy settings.
    pub use_system_proxy: bool,
    pub user_agent: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            use_system_proxy: true,
            user_agent: concat!("OxideAPI/", env!("CARGO_PKG_VERSION")).to_string(),
        }
    }
}

/// Measured timings. `None` means "not observed", never "zero".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timing {
    /// Start of execution until the body was fully read (all redirects included).
    pub total: Duration,
    /// DNS lookup of the final hop, if a new connection was made.
    pub dns: Option<Duration>,
    /// Connection setup of the final hop (DNS + TCP + TLS), if a new connection was made.
    pub connect: Option<Duration>,
    /// Whether the final hop reused a pooled connection.
    pub connection_reused: bool,
    /// Final hop: request sent until response headers received.
    pub time_to_headers: Duration,
    /// Final hop: headers received until body complete.
    pub download: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedirectHop {
    pub status: u16,
    pub method: String,
    /// The URL that answered with the redirect (redacted if it carried secrets).
    pub from: String,
    pub location: String,
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: Option<&'static str>,
    pub version: String,
    pub headers: Vec<(String, String)>,
    /// Decoded body (content-encoding removed), possibly truncated.
    pub body: Vec<u8>,
    /// The body exceeded `max_body_bytes` and was cut off.
    pub body_truncated: bool,
    pub final_url: Url,
    pub redirects: Vec<RedirectHop>,
    pub timing: Timing,
    pub remote_addr: Option<SocketAddr>,
    pub tls_version: Option<String>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Keep cookie sessions within an origin, including its scheme and port.
#[derive(Default)]
struct SessionCookies(Mutex<HashMap<url::Origin, reqwest::cookie::Jar>>);

impl reqwest::cookie::CookieStore for SessionCookies {
    fn set_cookies(
        &self,
        headers: &mut dyn Iterator<Item = &reqwest::header::HeaderValue>,
        url: &Url,
    ) {
        let mut jars = self.0.lock().unwrap_or_else(|error| error.into_inner());
        jars.entry(url.origin())
            .or_default()
            .set_cookies(headers, url);
    }

    fn cookies(&self, url: &Url) -> Option<reqwest::header::HeaderValue> {
        let jars = self.0.lock().unwrap_or_else(|error| error.into_inner());
        jars.get(&url.origin())?.cookies(url)
    }
}

/// Executes requests. Cheap to share (`Arc`) and safe to use concurrently.
pub struct HttpEngine {
    config: EngineConfig,
    clients: Mutex<HashMap<bool, reqwest::Client>>,
    // Keep sessions established with TLS verification disabled separate.
    session_cookies: Option<[Arc<SessionCookies>; 2]>,
}

impl HttpEngine {
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config,
            clients: Mutex::new(HashMap::new()),
            session_cookies: None,
        }
    }

    /// Enables a session-only cookie jar for the interactive client.
    pub fn with_session_cookies(config: EngineConfig) -> Self {
        Self {
            session_cookies: Some([Arc::default(), Arc::default()]),
            ..Self::new(config)
        }
    }

    pub fn clear_session_cookies(&self) {
        if let Some(jars) = &self.session_cookies {
            for jar in jars {
                jar.0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clear();
            }
        }
    }

    fn client(&self, verify_tls: bool) -> Result<reqwest::Client, HttpError> {
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = clients.get(&verify_tls) {
            return Ok(c.clone());
        }
        let mut b = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(TimedResolver))
            .connector_layer(ConnectTimingLayer)
            .tls_info(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .user_agent(self.config.user_agent.clone());
        if let Some(jars) = &self.session_cookies {
            b = b.cookie_provider(jars[usize::from(verify_tls)].clone());
        }
        if !self.config.use_system_proxy {
            b = b.no_proxy();
        }
        if !verify_tls {
            b = b
                .tls_danger_accept_invalid_certs(true)
                .tls_danger_accept_invalid_hostnames(true);
        }
        let client = b.build().map_err(|e| {
            HttpError::new(
                FailureKind::Other,
                Phase::Send,
                "Could not initialize HTTP client",
            )
            .with_chain(e.to_string())
        })?;
        clients.insert(verify_tls, client.clone());
        Ok(client)
    }

    /// Resolves variables and executes. Resolution errors are reported as
    /// [`Phase::UrlValidation`] failures without touching the network.
    pub async fn send(
        &self,
        spec: &RequestSpec,
        vars: &Variables,
        cancel: CancellationToken,
    ) -> Result<HttpResponse, HttpError> {
        let resolved = oxide_core::resolve(spec, vars).map_err(|e| HttpError::from_resolve(&e))?;
        self.execute(&resolved, cancel).await
    }

    /// Executes a resolved request, following redirects according to its settings.
    pub async fn execute(
        &self,
        req: &ResolvedRequest,
        cancel: CancellationToken,
    ) -> Result<HttpResponse, HttpError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(HttpError::cancelled()),
            r = self.execute_inner(req) => r,
        }
    }

    async fn execute_inner(&self, req: &ResolvedRequest) -> Result<HttpResponse, HttpError> {
        let started = Instant::now();
        let deadline = TokioInstant::now() + req.settings.timeout;
        let client = self.client(req.settings.verify_tls)?;

        let mut method = req.method.clone();
        let mut url = req.url.clone();
        let mut headers = req.headers.clone();
        let mut body = files::prepare(&req.body).await?;
        let mut redirects = Vec::new();

        loop {
            let host = url.host_str().unwrap_or_default().to_string();
            let recorder = Recorder::default();
            let builder = build_request(&client, &method, &url, &headers, &body)?;
            let sent_at = Instant::now();
            let send = probe::observe(recorder.clone(), builder.send());
            let resp = match tokio::time::timeout_at(deadline, send).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => return Err(classify(&e, &recorder.snapshot(), &host)),
                Err(_) => {
                    let observed = recorder.snapshot();
                    let mut err =
                        HttpError::timeout(pending_phase(&observed), req.settings.timeout);
                    err.dns = observed.dns.filter(|_| !observed.dns_failed);
                    err.connect = observed.connect.filter(|_| !observed.connect_failed);
                    return Err(err);
                }
            };
            let headers_at = Instant::now();
            let observed = recorder.snapshot();

            let status = resp.status();
            if req.settings.follow_redirects
                && status.is_redirection()
                && let Some(location) = resp.headers().get(reqwest::header::LOCATION)
            {
                let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
                let next = url.join(&location).map_err(|e| {
                    HttpError::new(
                        FailureKind::InvalidRedirect,
                        Phase::Response,
                        "Invalid redirect",
                    )
                    .with_chain(format!("Location {location:?}: {e}"))
                })?;
                if !matches!(next.scheme(), "http" | "https") {
                    return Err(HttpError::new(
                        FailureKind::InvalidRedirect,
                        Phase::Response,
                        "Redirect to unsupported scheme",
                    )
                    .with_chain(format!("Location: {location}")));
                }
                redirects.push(RedirectHop {
                    status: status.as_u16(),
                    method: method.to_string(),
                    from: if req.url_sensitive {
                        oxide_core::resolve::redact_url(&url, req.path_sensitive)
                    } else {
                        url.to_string()
                    },
                    location: next.to_string(),
                });
                if redirects.len() as u32 > req.settings.max_redirects {
                    return Err(HttpError::new(
                        FailureKind::TooManyRedirects,
                        Phase::Response,
                        "Too many redirects",
                    )
                    .with_chain(format!(
                        "Stopped after {} redirects (limit {}).",
                        redirects.len(),
                        req.settings.max_redirects
                    )));
                }
                // RFC 9110 §15.4: 303 always, and 301/302 for POST, switch to GET without body.
                let code = status.as_u16();
                if code == 303 || (matches!(code, 301 | 302) && method == Method::Post) {
                    if method != Method::Head {
                        method = Method::Get;
                    }
                    body = SendBody::None;
                    headers.retain(|h| {
                        !h.name.eq_ignore_ascii_case("content-type")
                            && !h.name.eq_ignore_ascii_case("content-length")
                    });
                }
                // Never forward credentials to a different origin.
                if next.origin() != url.origin() {
                    headers.retain(|h| !h.sensitive);
                }
                url = next;
                continue;
            }

            let version = format!("{:?}", resp.version());
            let remote_addr = resp.remote_addr();
            let tls_version = resp
                .extensions()
                .get::<reqwest::tls::TlsInfo>()
                .and_then(|t| t.version())
                .map(|v| format!("{v:?}"));
            let resp_headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .map(|(n, v)| {
                    (
                        n.as_str().to_string(),
                        String::from_utf8_lossy(v.as_bytes()).into_owned(),
                    )
                })
                .collect();
            let final_url = resp.url().clone();

            let (body_bytes, truncated) =
                read_body(resp, req.settings.max_body_bytes, deadline, &host)
                    .await
                    .map_err(|e| match e {
                        BodyError::Timeout => HttpError::timeout(Phase::Body, req.settings.timeout),
                        BodyError::Read(e) => e,
                    })?;
            let done = Instant::now();

            return Ok(HttpResponse {
                status: status.as_u16(),
                reason: status.canonical_reason(),
                version,
                headers: resp_headers,
                body: body_bytes,
                body_truncated: truncated,
                final_url,
                redirects,
                timing: Timing {
                    total: done - started,
                    dns: observed.dns,
                    connect: observed.connect,
                    connection_reused: !observed.connect_started,
                    time_to_headers: headers_at - sent_at,
                    download: done - headers_at,
                },
                remote_addr,
                tls_version,
            });
        }
    }
}

impl HttpError {
    pub(crate) fn with_chain(mut self, text: String) -> Self {
        if self.explanation.is_empty() {
            self.explanation = text.clone();
        }
        self.chain.push(text);
        self
    }
}

/// Which phase a request was in when it ran out of time.
fn pending_phase(o: &Observed) -> Phase {
    if o.connect_started && o.connect.is_none() {
        if o.dns.is_none() {
            Phase::Dns
        } else {
            Phase::Connect
        }
    } else {
        Phase::Response
    }
}

fn build_request(
    client: &reqwest::Client,
    method: &Method,
    url: &Url,
    headers: &[oxide_core::ResolvedHeader],
    body: &SendBody,
) -> Result<reqwest::RequestBuilder, HttpError> {
    let m = reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut b = client.request(m, url.clone());
    for h in headers {
        // The form builder supplies the boundary and length for the encoded parts.
        if matches!(body, SendBody::Multipart(_))
            && (h.name.eq_ignore_ascii_case("content-type")
                || h.name.eq_ignore_ascii_case("content-length"))
        {
            continue;
        }
        b = b.header(h.name.as_str(), h.value.as_str());
    }
    let has = |name: &str| headers.iter().any(|h| h.name.eq_ignore_ascii_case(name));
    if !has("accept") {
        b = b.header(reqwest::header::ACCEPT, "*/*");
    }
    Ok(match body {
        SendBody::None => b,
        SendBody::Bytes {
            content,
            content_type,
        } => {
            if let Some(ct) = content_type {
                b = b.header(reqwest::header::CONTENT_TYPE, *ct);
            }
            b.body(content.clone())
        }
        SendBody::Multipart(parts) => {
            let mut form = reqwest::multipart::Form::new();
            for p in parts {
                let (name, part, content_type) = match p {
                    SendPart::Text {
                        name,
                        value,
                        content_type,
                    } => (
                        name,
                        reqwest::multipart::Part::text(value.clone()),
                        content_type,
                    ),
                    SendPart::File {
                        name,
                        file_name,
                        content,
                        content_type,
                    } => (
                        name,
                        reqwest::multipart::Part::bytes(content.clone())
                            .file_name(file_name.clone()),
                        content_type,
                    ),
                };
                let part = if content_type.is_empty() {
                    part
                } else {
                    part.mime_str(content_type).map_err(|_| {
                        HttpError::new(FailureKind::Other, Phase::Prepare, "Invalid multipart content type")
                            .hint(format!("Enter a MIME type such as application/json in multipart field {name:?}."))
                    })?
                };
                form = form.part(name.clone(), part);
            }
            b.multipart(form)
        }
    })
}

enum BodyError {
    Timeout,
    Read(HttpError),
}

async fn read_body(
    mut resp: reqwest::Response,
    limit: u64,
    deadline: TokioInstant,
    host: &str,
) -> Result<(Vec<u8>, bool), BodyError> {
    let hint = resp
        .content_length()
        .unwrap_or(0)
        .min(limit)
        .min(64 * 1024 * 1024) as usize;
    let mut buf = Vec::with_capacity(hint);
    loop {
        let chunk = match tokio::time::timeout_at(deadline, resp.chunk()).await {
            Err(_) => return Err(BodyError::Timeout),
            Ok(Err(e)) => {
                let mut err = classify(&e, &Observed::default(), host);
                err.phase = Phase::Body;
                return Err(BodyError::Read(err));
            }
            Ok(Ok(None)) => return Ok((buf, false)),
            Ok(Ok(Some(c))) => c,
        };
        let room = (limit as usize).saturating_sub(buf.len());
        if chunk.len() > room {
            buf.extend_from_slice(&chunk[..room]);
            return Ok((buf, true));
        }
        buf.extend_from_slice(&chunk);
    }
}
