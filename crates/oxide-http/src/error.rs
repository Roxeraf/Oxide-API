//! Deterministic classification of request failures.
//!
//! Classification inspects the typed error chain (our own DNS error, rustls,
//! hyper and `std::io` errors) and the phases that were observed before the
//! failure. Message text is only used as a last resort for errors that have no
//! typed representation (e.g. a refused proxy tunnel).

use std::error::Error as StdError;
use std::fmt;

use oxide_core::ResolveError;

use crate::probe::{DnsError, Observed};

/// Where in the request lifecycle a failure happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    UrlValidation,
    /// Reading files for the request body.
    Prepare,
    /// Getting an OAuth 2.0 access token (the token request itself failed or was rejected).
    Auth,
    Dns,
    /// TCP connect (and TLS handshake when the error does not tell them apart).
    Connect,
    Tls,
    /// Writing the request.
    Send,
    /// Waiting for / reading response headers.
    Response,
    /// Reading the response body.
    Body,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Phase::UrlValidation => "URL validation",
            Phase::Prepare => "Request body files",
            Phase::Auth => "OAuth 2.0 token",
            Phase::Dns => "DNS resolution",
            Phase::Connect => "TCP connection",
            Phase::Tls => "TLS handshake",
            Phase::Send => "HTTP request",
            Phase::Response => "Server response",
            Phase::Body => "Response body",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FailureKind {
    InvalidRequest,
    DnsResolution,
    ConnectionRefused,
    NetworkUnreachable,
    ConnectionReset,
    TlsCertificateExpired,
    TlsCertificateNotYetValid,
    TlsHostnameMismatch {
        presented: Vec<String>,
    },
    TlsUnknownIssuer,
    TlsCertificateRevoked,
    TlsNotTlsServer,
    TlsHandshake,
    Proxy,
    Timeout,
    ConnectionClosed,
    Protocol,
    TooManyRedirects,
    InvalidRedirect,
    /// A file for the request body could not be read.
    FileUnreadable,
    /// The token endpoint answered but did not issue a token.
    TokenRejected,
    Cancelled,
    Other,
}

/// A classified, user-presentable failure.
#[derive(Clone, Debug)]
pub struct HttpError {
    pub kind: FailureKind,
    pub phase: Phase,
    /// One line, e.g. "Certificate hostname mismatch".
    pub title: String,
    /// What happened, in plain language.
    pub explanation: String,
    /// Concrete next steps.
    pub hints: Vec<String>,
    /// The raw error chain, outermost first, for the "technical details" view.
    pub chain: Vec<String>,
    /// DNS lookup time measured before the failure, if a lookup happened.
    pub dns: Option<std::time::Duration>,
    /// Connection setup time measured before the failure, if it completed.
    pub connect: Option<std::time::Duration>,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.phase.label(), self.title)
    }
}

impl StdError for HttpError {}

impl HttpError {
    pub(crate) fn new(kind: FailureKind, phase: Phase, title: impl Into<String>) -> Self {
        Self {
            kind,
            phase,
            title: title.into(),
            explanation: String::new(),
            hints: Vec::new(),
            chain: Vec::new(),
            dns: None,
            connect: None,
        }
    }

    pub(crate) fn explain(mut self, text: impl Into<String>) -> Self {
        self.explanation = text.into();
        self
    }

    pub(crate) fn hint(mut self, text: impl Into<String>) -> Self {
        self.hints.push(text.into());
        self
    }

    /// An unexpected internal failure (e.g. a worker task panicked).
    pub fn from_internal(detail: String) -> Self {
        let mut e =
            Self::new(FailureKind::Other, Phase::Send, "Internal error").explain(detail.clone());
        e.chain.push(detail);
        e
    }

    pub(crate) fn cancelled() -> Self {
        Self::new(FailureKind::Cancelled, Phase::Send, "Request cancelled")
            .explain("The request was cancelled before it completed.")
    }

    pub(crate) fn from_resolve(e: &ResolveError) -> Self {
        let title = match e {
            ResolveError::Unresolved(_) => "Unresolved variables",
            ResolveError::EmptyUrl => "URL is empty",
            ResolveError::InvalidUrl { .. } => "Invalid URL",
            ResolveError::UnsupportedScheme(_) => "Unsupported URL scheme",
            ResolveError::InvalidHeader { .. } => "Invalid header",
            ResolveError::MissingPathVariables(_) => "Path variables without a value",
            ResolveError::OAuth2(_) => "OAuth 2.0 settings incomplete",
            ResolveError::MissingToken => "No OAuth 2.0 token",
            ResolveError::EmptyFilePath(_) => "No file chosen",
        };
        let mut err = Self::new(FailureKind::InvalidRequest, Phase::UrlValidation, title)
            .explain(format!("{e}. No network connection was attempted."));
        if matches!(e, ResolveError::Unresolved(_)) {
            err = err.hint(
                "Define the variables in the active environment or select another environment.",
            );
        }
        if matches!(e, ResolveError::MissingPathVariables(_)) {
            err = err.hint("Enter a value for each :name in the Params tab.");
        }
        err.chain = vec![e.to_string()];
        err
    }

    pub(crate) fn timeout(phase: Phase, after: std::time::Duration) -> Self {
        let mut e = Self::new(FailureKind::Timeout, phase, "Timed out").explain(format!(
            "No result within the configured timeout of {} during: {}.",
            oxide_core::format::human_duration(after),
            phase.label()
        ));
        e = match phase {
            Phase::Dns => e.hint("The DNS server did not answer in time. Check your network or DNS settings."),
            Phase::Connect | Phase::Tls => e
                .hint("The host did not accept the connection in time. A firewall may be silently dropping packets.")
                .hint("Check that host and port are correct and reachable from this network (VPN?)."),
            Phase::Response | Phase::Send => e
                .hint("The connection was established but the server did not respond in time.")
                .hint("The server may be overloaded or the operation is slow; consider a longer timeout."),
            Phase::Body => e.hint("The server started responding but the body did not finish in time."),
            Phase::UrlValidation | Phase::Prepare => e,
            Phase::Auth => e.hint("The token endpoint did not answer in time."),
        };
        e
    }
}

/// Iterates over an error and its sources, descending into `io::Error`
/// payloads (which `io::Error::source` skips).
fn chain<'a>(err: &'a (dyn StdError + 'static)) -> Vec<&'a (dyn StdError + 'static)> {
    let mut out = Vec::new();
    let mut cur = Some(err);
    while let Some(e) = cur {
        out.push(e);
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && let Some(inner) = io.get_ref()
        {
            cur = Some(inner as &(dyn StdError + 'static));
            continue;
        }
        cur = e.source();
    }
    out
}

fn find<'a, T: StdError + 'static>(chain: &[&'a (dyn StdError + 'static)]) -> Option<&'a T> {
    chain.iter().find_map(|e| e.downcast_ref::<T>())
}

/// Classifies a reqwest error using the phases observed before it occurred.
pub(crate) fn classify(err: &reqwest::Error, observed: &Observed, host: &str) -> HttpError {
    let links = chain(err);
    let texts: Vec<String> = links.iter().map(|e| e.to_string()).collect();
    let all_text = texts.join(" | ").to_ascii_lowercase();

    let mut out = classify_inner(err, &links, &all_text, observed, host);
    // Drop consecutive duplicates (wrappers often repeat their source's text).
    let mut chain_text = texts;
    chain_text.dedup();
    out.chain = chain_text;
    out.dns = observed.dns.filter(|_| !observed.dns_failed);
    out.connect = observed.connect.filter(|_| !observed.connect_failed);
    out
}

fn classify_inner(
    err: &reqwest::Error,
    links: &[&(dyn StdError + 'static)],
    all_text: &str,
    observed: &Observed,
    host: &str,
) -> HttpError {
    use FailureKind as K;

    if let Some(dns) = find::<DnsError>(links) {
        return HttpError::new(
            K::DnsResolution,
            Phase::Dns,
            "Host name could not be resolved",
        )
        .explain(format!(
            "The system resolver could not find an address for \"{}\" ({}).",
            dns.host, dns.source
        ))
        .hint("Check the host name for typos.")
        .hint("If the host is internal, make sure you are connected to the right network or VPN.");
    }

    if let Some(tls) = find::<rustls::Error>(links) {
        return classify_tls(tls, host);
    }

    if err.is_redirect() {
        return HttpError::new(K::TooManyRedirects, Phase::Response, "Redirect failed")
            .explain(err.to_string());
    }

    // Proxy tunnel refusals have no typed error in reqwest.
    if all_text.contains("tunnel") || all_text.contains("proxy") {
        return HttpError::new(K::Proxy, Phase::Connect, "Proxy refused the connection")
            .explain("The request was sent through an HTTP proxy and the proxy rejected or failed the tunnel.")
            .hint("Check the proxy settings (HTTPS_PROXY / HTTP_PROXY / NO_PROXY) and whether the proxy allows this host.");
    }

    if let Some(io) = find::<std::io::Error>(links) {
        use std::io::ErrorKind as IoKind;
        let connecting =
            err.is_connect() || (observed.connect_started && observed.connect.is_none());
        match io.kind() {
            IoKind::ConnectionRefused => {
                return HttpError::new(K::ConnectionRefused, Phase::Connect, "Connection refused")
                    .explain(format!(
                        "The host {host} was reached, but nothing is accepting connections on that port."
                    ))
                    .hint("Check that the server is running and listening on the expected port.")
                    .hint("Check the port in the URL (http defaults to 80, https to 443).");
            }
            IoKind::NetworkUnreachable | IoKind::HostUnreachable | IoKind::AddrNotAvailable => {
                return HttpError::new(K::NetworkUnreachable, Phase::Connect, "Host unreachable")
                    .explain(format!("There is no network route to {host}."))
                    .hint("Check your network connection, VPN and firewall.");
            }
            IoKind::TimedOut if connecting => {
                return HttpError::new(K::Timeout, Phase::Connect, "Connection timed out")
                    .explain(format!(
                        "The TCP connection to {host} could not be established in time."
                    ))
                    .hint("A firewall may be dropping packets, or the host/port is wrong.");
            }
            IoKind::ConnectionReset | IoKind::ConnectionAborted | IoKind::BrokenPipe => {
                let phase = if connecting {
                    Phase::Connect
                } else {
                    Phase::Response
                };
                return HttpError::new(K::ConnectionReset, phase, "Connection reset by peer")
                    .explain("The remote side closed the connection abruptly.")
                    .hint("The server may have crashed, rejected the request, or a middlebox interfered.");
            }
            _ => {}
        }
    }

    if let Some(h) = find::<hyper::Error>(links) {
        if h.is_incomplete_message() || h.is_closed() {
            return HttpError::new(K::ConnectionClosed, Phase::Response, "Server closed the connection")
                .explain("The connection was closed before a complete response was received.")
                .hint("If this is an https server, check that the URL does not use http:// (or vice versa).")
                .hint("The server may have crashed or dropped the request.");
        }
        if h.is_parse() || h.is_parse_status() {
            return HttpError::new(K::Protocol, Phase::Response, "Invalid HTTP response")
                .explain("The server answered with something that is not valid HTTP.")
                .hint(
                    "Check that the port serves HTTP and that the scheme (http/https) is right.",
                );
        }
    }

    if err.is_body() || err.is_decode() {
        return HttpError::new(K::Protocol, Phase::Body, "Response body could not be read")
            .explain(err.to_string());
    }

    let phase = if err.is_connect() {
        Phase::Connect
    } else if err.is_request() {
        Phase::Send
    } else {
        Phase::Response
    };
    HttpError::new(K::Other, phase, "Request failed").explain(err.to_string())
}

fn classify_tls(tls: &rustls::Error, host: &str) -> HttpError {
    use FailureKind as K;
    use rustls::CertificateError as C;
    let base = |kind, title: &str| HttpError::new(kind, Phase::Tls, title);
    match tls {
        rustls::Error::InvalidCertificate(cert) => match cert {
            C::Expired | C::ExpiredContext { .. } => base(K::TlsCertificateExpired, "Certificate expired")
                .explain(format!("The certificate presented by {host} has expired. {cert}"))
                .hint("The server's certificate must be renewed. If you control the server, renew it.")
                .hint("Also verify that this computer's clock is correct."),
            C::NotValidYet | C::NotValidYetContext { .. } => {
                base(K::TlsCertificateNotYetValid, "Certificate not yet valid")
                    .explain(format!("The certificate presented by {host} is not valid yet. {cert}"))
                    .hint("Check this computer's date and time.")
            }
            C::NotValidForName | C::NotValidForNameContext { .. } => {
                let presented = match cert {
                    C::NotValidForNameContext { presented, .. } => presented.clone(),
                    _ => Vec::new(),
                };
                let mut e = base(
                    K::TlsHostnameMismatch {
                        presented: presented.clone(),
                    },
                    "Certificate hostname mismatch",
                )
                .explain(format!("The certificate is not valid for \"{host}\"."));
                if !presented.is_empty() {
                    e.explanation
                        .push_str(&format!(" It is valid for: {}.", presented.join(", ")));
                }
                e.hint("Use a host name that the certificate covers, or fix the certificate's Subject Alternative Names.")
            }
            C::UnknownIssuer => base(K::TlsUnknownIssuer, "Untrusted certificate issuer")
                .explain(format!(
                    "The certificate chain presented by {host} does not lead to a certificate authority trusted by this system."
                ))
                .hint("The server may use a self-signed or internal CA certificate.")
                .hint("Install the issuing CA in the operating system's trust store, or ask the server owner to send the full chain."),
            C::Revoked => base(K::TlsCertificateRevoked, "Certificate revoked")
                .explain(format!("The certificate presented by {host} has been revoked by its issuer.")),
            other => base(K::TlsHandshake, "Certificate rejected")
                .explain(format!("The certificate presented by {host} was rejected: {other}.")),
        },
        rustls::Error::InvalidMessage(_) | rustls::Error::InappropriateMessage { .. } => {
            base(K::TlsNotTlsServer, "Server did not speak TLS")
                .explain("The TLS handshake received data that is not TLS.")
                .hint("The port probably serves plain HTTP: try http:// instead of https://.")
        }
        rustls::Error::AlertReceived(alert) => base(K::TlsHandshake, "TLS handshake rejected by server")
            .explain(format!("The server aborted the handshake with alert: {alert:?}."))
            .hint("The server may require a client certificate or a TLS version/cipher this client does not offer."),
        other => base(K::TlsHandshake, "TLS handshake failed").explain(other.to_string()),
    }
}
