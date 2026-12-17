//! OAuth 2.0 access tokens: fetched from the token endpoint (client
//! credentials and password grants), cached in memory until they expire,
//! renewed with a refresh token when the server issued one, and fetched
//! again once if the API answers 401 to a cached token.
//!
//! Tokens are never written to disk, history or logs.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use oxide_core::{
    Auth, OAuth2Grant, RequestSettings, RequestSpec, ResolvedBody, ResolvedHeader, ResolvedOAuth2,
    ResolvedRequest, Variables, resolve_oauth2, resolve_with_token,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::engine::{HttpEngine, HttpResponse};
use crate::error::{FailureKind, HttpError, Phase};

/// A token is renewed this long before it expires, so it does not expire in flight.
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct AccessToken {
    pub value: String,
    /// `token_type` from the token response (usually `Bearer`).
    pub token_type: Option<String>,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
    pub obtained_at: SystemTime,
    obtained: Instant,
    /// `None` when the server did not say (`expires_in` missing).
    pub lifetime: Option<Duration>,
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessToken")
            .field("token_type", &self.token_type)
            .field("lifetime", &self.lifetime)
            .finish_non_exhaustive()
    }
}

impl AccessToken {
    fn usable(&self) -> bool {
        self.lifetime
            .is_none_or(|l| self.obtained.elapsed() + EXPIRY_MARGIN < l)
    }

    /// Time until it expires; `None` if unknown, zero if expired.
    pub fn remaining(&self) -> Option<Duration> {
        self.lifetime
            .map(|l| l.saturating_sub(self.obtained.elapsed()))
    }
}

/// What the UI shows about the token for a set of OAuth 2.0 settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenStatus {
    None,
    /// Valid; time left if the server said how long it lives.
    Valid(Option<Duration>),
    Expired,
}

/// In-memory tokens, keyed by [`ResolvedOAuth2::cache_key`]. Shared by all requests.
#[derive(Default)]
pub struct TokenCache {
    tokens: Mutex<HashMap<String, AccessToken>>,
}

impl TokenCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn usable(&self, key: &str) -> Option<AccessToken> {
        self.tokens
            .lock()
            .unwrap()
            .get(key)
            .filter(|t| t.usable())
            .cloned()
    }

    fn refresh_token(&self, key: &str) -> Option<String> {
        self.tokens
            .lock()
            .unwrap()
            .get(key)
            .and_then(|t| t.refresh_token.clone())
    }

    fn put(&self, key: String, token: AccessToken) {
        self.tokens.lock().unwrap().insert(key, token);
    }

    pub fn remove(&self, key: &str) {
        self.tokens.lock().unwrap().remove(key);
    }

    pub fn clear(&self) {
        self.tokens.lock().unwrap().clear();
    }

    /// Every access and refresh token held, so callers can redact them from
    /// anything they show (e.g. an echo endpoint returning the request).
    pub fn secret_values(&self) -> Vec<String> {
        self.tokens
            .lock()
            .unwrap()
            .values()
            .flat_map(|t| std::iter::once(t.value.clone()).chain(t.refresh_token.clone()))
            .collect()
    }

    pub fn status(&self, key: &str) -> TokenStatus {
        match self.tokens.lock().unwrap().get(key) {
            None => TokenStatus::None,
            Some(t) if t.usable() => TokenStatus::Valid(t.remaining()),
            Some(_) => TokenStatus::Expired,
        }
    }
}

enum Grant<'a> {
    Configured,
    Refresh(&'a str),
    Code { code: &'a str, verifier: &'a str },
}

impl HttpEngine {
    /// Fetches a new token from the token endpoint and caches it.
    pub async fn fetch_token(
        &self,
        cfg: &ResolvedOAuth2,
        settings: &RequestSettings,
        cache: &TokenCache,
        cancel: CancellationToken,
    ) -> Result<AccessToken, HttpError> {
        if cfg.grant == OAuth2Grant::AuthorizationCodePkce {
            return Err(rejected(
                "Browser login required".into(),
                "Open the authentication settings and choose Sign in with browser.".into(),
            ));
        }
        let token = self
            .token_request(cfg, Grant::Configured, settings, cancel)
            .await?;
        cache.put(cfg.cache_key(), token.clone());
        Ok(token)
    }

    pub async fn exchange_browser_code(
        &self,
        cfg: &ResolvedOAuth2,
        code: &str,
        verifier: &str,
        cache: &TokenCache,
        cancel: CancellationToken,
    ) -> Result<AccessToken, HttpError> {
        let token = self
            .token_request(
                cfg,
                Grant::Code { code, verifier },
                &RequestSettings::default(),
                cancel.clone(),
            )
            .await?;
        if !cancel.is_cancelled() {
            cache.put(cfg.cache_key(), token.clone());
        }
        Ok(token)
    }

    /// A usable token: cached, renewed with the refresh token, or fetched.
    async fn token_for(
        &self,
        cfg: &ResolvedOAuth2,
        settings: &RequestSettings,
        cache: &TokenCache,
        cancel: CancellationToken,
    ) -> Result<(AccessToken, bool), HttpError> {
        let key = cfg.cache_key();
        if let Some(t) = cache.usable(&key) {
            return Ok((t, true));
        }
        if let Some(refresh) = cache.refresh_token(&key) {
            match self
                .token_request(cfg, Grant::Refresh(&refresh), settings, cancel.clone())
                .await
            {
                Ok(mut t) => {
                    // Servers may omit a new refresh token: keep the old one.
                    t.refresh_token.get_or_insert(refresh);
                    cache.put(key, t.clone());
                    return Ok((t, false));
                }
                Err(e) if e.kind == FailureKind::Cancelled => return Err(e),
                Err(e) => tracing::debug!(error = %e, "refresh failed, fetching a new token"),
            }
        }
        let t = self.fetch_token(cfg, settings, cache, cancel).await?;
        Ok((t, false))
    }

    /// Sends a request whose auth is already resolved (no `Inherit`). For
    /// OAuth 2.0 the token is taken from `cache` or fetched first; if the API
    /// answers 401 to a cached token, a new token is fetched and the request
    /// is sent once more.
    pub async fn send_authorized(
        &self,
        spec: &RequestSpec,
        vars: &Variables,
        cache: &TokenCache,
        cancel: CancellationToken,
    ) -> Result<HttpResponse, HttpError> {
        let Auth::OAuth2(o) = &spec.auth else {
            return self.send(spec, vars, cancel).await;
        };
        let cfg = resolve_oauth2(o, vars).map_err(|e| HttpError::from_resolve(&e))?;
        let (token, cached) = self
            .token_for(&cfg, &spec.settings, cache, cancel.clone())
            .await?;
        let resp = self
            .send_with(spec, vars, &token.value, cancel.clone())
            .await?;
        if resp.status != 401 || !cached {
            return Ok(resp);
        }
        if cfg.grant == OAuth2Grant::AuthorizationCodePkce {
            let key = cfg.cache_key();
            let refresh = cache.refresh_token(&key);
            cache.remove(&key);
            let Some(refresh) = refresh else {
                return Ok(resp);
            };
            let mut token = self
                .token_request(
                    &cfg,
                    Grant::Refresh(&refresh),
                    &spec.settings,
                    cancel.clone(),
                )
                .await?;
            token.refresh_token.get_or_insert(refresh);
            cache.put(key, token.clone());
            return self.send_with(spec, vars, &token.value, cancel).await;
        }
        cache.remove(&cfg.cache_key());
        let token = self
            .fetch_token(&cfg, &spec.settings, cache, cancel.clone())
            .await?;
        self.send_with(spec, vars, &token.value, cancel).await
    }

    async fn send_with(
        &self,
        spec: &RequestSpec,
        vars: &Variables,
        token: &str,
        cancel: CancellationToken,
    ) -> Result<HttpResponse, HttpError> {
        let resolved =
            resolve_with_token(spec, vars, Some(token)).map_err(|e| HttpError::from_resolve(&e))?;
        self.execute(&resolved, cancel).await
    }

    async fn token_request(
        &self,
        cfg: &ResolvedOAuth2,
        grant: Grant<'_>,
        settings: &RequestSettings,
        cancel: CancellationToken,
    ) -> Result<AccessToken, HttpError> {
        let (mut form, mut auth_header) = cfg.token_request();
        let browser = cfg.grant == OAuth2Grant::AuthorizationCodePkce;
        if browser && cfg.client_secret.is_empty() {
            auth_header = None;
            if !form.iter().any(|(name, _)| name == "client_id") {
                form.push(("client_id".into(), cfg.client_id.clone()));
            }
        }
        match grant {
            Grant::Refresh(refresh) => {
                form.retain(|(k, _)| matches!(k.as_str(), "client_id" | "client_secret" | "scope"));
                form.insert(0, ("grant_type".into(), "refresh_token".into()));
                form.insert(1, ("refresh_token".into(), refresh.to_string()));
            }
            Grant::Code { code, verifier } => {
                form.retain(|(k, _)| {
                    !matches!(k.as_str(), "code" | "code_verifier" | "redirect_uri")
                });
                let redirect = cfg.redirect_url.as_ref().ok_or_else(|| {
                    rejected(
                        "Invalid browser login".into(),
                        "The redirect URL is missing.".into(),
                    )
                })?;
                form.extend([
                    ("code".into(), code.into()),
                    ("code_verifier".into(), verifier.into()),
                    ("redirect_uri".into(), redirect.to_string()),
                ]);
            }
            Grant::Configured => {}
        }
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().map(|(k, v)| (k, v)))
            .finish();
        let mut headers = vec![ResolvedHeader {
            name: "Accept".into(),
            value: "application/json".into(),
            sensitive: false,
        }];
        if let Some(h) = auth_header {
            headers.push(ResolvedHeader {
                name: "Authorization".into(),
                value: h,
                sensitive: true,
            });
        }
        let req = ResolvedRequest {
            method: oxide_core::Method::Post,
            url: cfg.token_url.clone(),
            url_sensitive: false,
            path_sensitive: false,
            headers,
            body: ResolvedBody::Bytes {
                content: body.into_bytes(),
                content_type: Some("application/x-www-form-urlencoded"),
            },
            settings: RequestSettings {
                // 307/308 keep the body; credentials are never sent to another origin.
                follow_redirects: !browser,
                max_body_bytes: 1024 * 1024,
                ..settings.clone()
            },
        };
        let host = cfg.token_url.host_str().unwrap_or("").to_string();
        let resp = self.execute(&req, cancel).await.map_err(|mut e| {
            if e.kind != FailureKind::Cancelled {
                e.title = format!("Token request: {}", e.title);
                e.explanation = format!(
                    "Getting the OAuth 2.0 token from {host} failed before the request was sent. {}",
                    e.explanation
                );
            }
            e
        })?;
        let parsed = parse_token_response(&resp, cfg);
        if browser {
            parsed.map_err(|_| {
                rejected(
                    format!("Token exchange rejected ({})", resp.status),
                    "Check the OAuth provider, redirect URL and client settings.".into(),
                )
            })
        } else {
            parsed
        }
    }
}

fn rejected(title: String, explanation: String) -> HttpError {
    HttpError::new(FailureKind::TokenRejected, Phase::Auth, title).explain(explanation)
}

fn parse_token_response(
    resp: &HttpResponse,
    cfg: &ResolvedOAuth2,
) -> Result<AccessToken, HttpError> {
    let text = String::from_utf8_lossy(&resp.body);
    let fields: HashMap<String, String> = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map
            .into_iter()
            .map(|(k, v)| {
                let v = match v {
                    Value::String(s) => s,
                    other => other.to_string(),
                };
                (k, v)
            })
            .collect(),
        // Some servers (e.g. GitHub) answer form-encoded.
        _ => url::form_urlencoded::parse(text.as_bytes())
            .into_owned()
            .collect(),
    };
    let snippet = || {
        let t: String = text.chars().take(400).collect();
        format!("HTTP {} from {}: {t}", resp.status, cfg.token_url)
    };
    let ok = (200..300).contains(&resp.status);
    if let (true, Some(token)) = (ok, fields.get("access_token").filter(|t| !t.is_empty())) {
        let lifetime = fields
            .get("expires_in")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(Duration::from_secs_f64);
        return Ok(AccessToken {
            value: token.clone(),
            token_type: fields.get("token_type").cloned(),
            refresh_token: fields
                .get("refresh_token")
                .filter(|r| !r.is_empty())
                .cloned(),
            scope: fields.get("scope").cloned(),
            obtained_at: SystemTime::now(),
            obtained: Instant::now(),
            lifetime,
        });
    }

    if ok {
        let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut e = rejected(
            "Token response without access_token".into(),
            format!(
                "The token endpoint answered {} but the response has no access_token field{}.",
                resp.status,
                if keys.is_empty() {
                    " (it is not a JSON object)".to_string()
                } else {
                    format!(" (fields: {})", keys.join(", "))
                }
            ),
        )
        .hint("Check that the token URL is the OAuth 2.0 token endpoint, not a login page.");
        e.chain.push(snippet());
        return Err(e);
    }

    let code = fields.get("error").cloned().unwrap_or_default();
    let description = fields
        .get("error_description")
        .or_else(|| fields.get("message"))
        .cloned()
        .unwrap_or_default();
    let mut e = rejected(
        if code.is_empty() {
            format!("Token request rejected ({})", resp.status)
        } else {
            format!("Token request rejected ({} {code})", resp.status)
        },
        if description.is_empty() {
            format!(
                "The token endpoint {} answered {} and issued no token. The request was not sent.",
                cfg.token_url, resp.status
            )
        } else {
            format!(
                "The token endpoint answered {}: {description}. The request was not sent.",
                resp.status
            )
        },
    );
    e = match (code.as_str(), resp.status) {
        ("invalid_client", _) => e
            .hint("Check the client ID and client secret.")
            .hint("Some servers expect the client credentials in the request body instead of a Basic header (or the other way round): change \"Client authentication\"."),
        ("invalid_grant", _) if cfg.grant == OAuth2Grant::ClientCredentials => e.hint(
            "Check the client ID, secret and client authentication setting with your API provider.",
        ),
        ("invalid_grant", _) => e.hint(
            "The username/password (or refresh token) was not accepted. Check the values in the variables or environment.",
        ),
        ("unauthorized_client" | "unsupported_grant_type", _) => {
            e.hint("This client is not allowed to use this grant type; check the grant type with the API provider.")
        }
        ("invalid_scope", _) => e.hint("Check the scope."),
        (_, 401) => e.hint("Check the client ID/secret and the username/password."),
        (_, 404 | 405) => e.hint("Check the token URL: the server has no token endpoint there."),
        _ => e,
    };
    e.chain.push(snippet());
    Err(e)
}
