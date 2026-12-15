//! Sending a saved or ad-hoc request on behalf of the CLI or an agent:
//! overrides, the checks in [`crate::guard`], history and a redacted summary.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use oxide_core::collection::{Collection, Environment};
use oxide_core::format::{BodyKind, detect_kind};
use oxide_core::{Body, KeyValue, Method, RequestSpec, Variables};
use oxide_http::{HttpEngine, HttpError, HttpResponse, TokenCache};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::guard::{self, Policy, Redactor};
use crate::library::Library;

/// Everything a send needs; shared by CLI commands and MCP tool calls.
pub struct Ctx {
    pub lib: Arc<Library>,
    pub engine: Arc<HttpEngine>,
    pub tokens: Arc<TokenCache>,
    pub policy: Policy,
    /// Agents always get redacted output; a person at the terminal may opt out.
    pub redact: bool,
}

/// Changes to a request for one send (nothing is saved).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Extra or replaced `{{variables}}` (not secret).
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    /// Values for `:name` path segments.
    #[serde(default)]
    pub path_variables: BTreeMap<String, String>,
    /// Query parameters to set (replacing ones with the same name).
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    /// Headers to set (replacing ones with the same name).
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// New body: a string, or a JSON value for JSON bodies, or an object of
    /// fields for form bodies.
    #[serde(default)]
    pub body: Option<serde_json::Value>,
    /// json, text, xml, form or none. Default: keep the request's type.
    #[serde(default)]
    pub body_type: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

fn set_kv(list: &mut Vec<KeyValue>, name: &str, value: &str, case_insensitive: bool) {
    let same = |n: &str| {
        if case_insensitive {
            n.eq_ignore_ascii_case(name)
        } else {
            n == name
        }
    };
    match list.iter_mut().find(|kv| same(&kv.name)) {
        Some(kv) => {
            kv.value = value.to_string();
            kv.enabled = true;
        }
        None => list.push(KeyValue::new(name, value)),
    }
}

impl Overrides {
    pub fn apply(&self, spec: &mut RequestSpec) -> Result<(), String> {
        if let Some(m) = &self.method {
            spec.method = Method::parse(m).map_err(|e| e.to_string())?;
        }
        if let Some(u) = &self.url {
            spec.url = u.clone();
        }
        for (k, v) in &self.path_variables {
            set_kv(&mut spec.path_vars, k.trim_start_matches(':'), v, false);
        }
        for (k, v) in &self.query {
            set_kv(&mut spec.query, k, v, false);
        }
        for (k, v) in &self.headers {
            set_kv(&mut spec.headers, k, v, true);
        }
        if let Some(t) = self.timeout_ms {
            spec.settings.timeout = Duration::from_millis(t.clamp(100, 300_000));
        }
        let kind = self.body_type.as_deref().map(str::to_ascii_lowercase);
        if kind.as_deref() == Some("none") {
            spec.body = Body::None;
            return Ok(());
        }
        let Some(body) = &self.body else {
            if let Some(k) = &kind {
                return Err(format!("body_type \"{k}\" given without a body"));
            }
            return Ok(());
        };
        let as_text = || match body {
            serde_json::Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        let kind = kind.unwrap_or_else(|| {
            match (&spec.body, body) {
                (Body::Xml(_), _) => "xml",
                (Body::Text(_), serde_json::Value::String(_)) => "text",
                (Body::FormUrlEncoded(_), serde_json::Value::Object(_)) => "form",
                (_, serde_json::Value::String(s))
                    if serde_json::from_str::<serde_json::Value>(s).is_err() =>
                {
                    "text"
                }
                _ => "json",
            }
            .to_string()
        });
        spec.body = match kind.as_str() {
            "json" => {
                let text = as_text();
                serde_json::from_str::<serde_json::Value>(&text)
                    .map_err(|e| format!("body is not valid JSON: {e}"))?;
                Body::Json(text)
            }
            "text" => Body::Text(as_text()),
            "xml" => Body::Xml(as_text()),
            "form" => {
                let serde_json::Value::Object(map) = body else {
                    return Err("a form body must be an object of fields".into());
                };
                Body::FormUrlEncoded(
                    map.iter()
                        .map(|(k, v)| {
                            let v = match v {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            KeyValue::new(k, v)
                        })
                        .collect(),
                )
            }
            other => {
                return Err(format!(
                    "body_type \"{other}\" is not one of json, text, xml, form, none (files cannot be sent by agents)"
                ));
            }
        };
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ResponseSummary {
    pub status: u16,
    pub reason: Option<String>,
    pub http_version: String,
    /// Total time in milliseconds (0.01 ms precision).
    pub time_ms: f64,
    pub size_bytes: usize,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirects: Option<usize>,
    pub headers: Vec<(String, String)>,
    pub content_type: Option<String>,
    /// Pretty-printed when JSON or XML; redacted; possibly truncated.
    pub body: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FailureSummary {
    pub failed_in: String,
    pub error: String,
    pub explanation: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum SendResult {
    Response(ResponseSummary),
    Failed(FailureSummary),
}

/// What to send: the request, where it comes from and its variables.
pub struct Prepared {
    pub spec: RequestSpec,
    pub collection: Option<Collection>,
    pub environment: Option<Environment>,
    pub vars: Variables,
    pub request_id: Option<String>,
}

impl Ctx {
    /// A saved request with overrides, auth inheritance resolved.
    pub fn prepare_saved(
        &self,
        collection: &str,
        request: &str,
        environment: Option<&str>,
        overrides: &Overrides,
    ) -> Result<Prepared, String> {
        let found = self.lib.request(collection, request)?;
        let env = self.lib.environment(environment)?;
        let mut spec = found.request.spec.clone();
        spec.auth = found.effective_auth();
        overrides.apply(&mut spec)?;
        let mut vars = Library::variables(Some(&found.collection), env.as_ref());
        for (k, v) in &overrides.variables {
            vars.set(k, v);
        }
        Ok(Prepared {
            spec,
            vars,
            request_id: Some(found.request.id.clone()),
            collection: Some(found.collection),
            environment: env,
        })
    }

    /// An ad-hoc request; variables from a collection and/or environment.
    pub fn prepare_adhoc(
        &self,
        method: &str,
        url: &str,
        collection: Option<&str>,
        environment: Option<&str>,
        overrides: &Overrides,
    ) -> Result<Prepared, String> {
        let method = Method::parse(method).map_err(|e| e.to_string())?;
        let mut spec = RequestSpec::new(method, url);
        let collection = collection.map(|c| self.lib.collection(c)).transpose()?;
        let env = self.lib.environment(environment)?;
        overrides.apply(&mut spec)?;
        let mut vars = Library::variables(collection.as_ref(), env.as_ref());
        for (k, v) in &overrides.variables {
            vars.set(k, v);
        }
        Ok(Prepared {
            spec,
            vars,
            request_id: None,
            collection,
            environment: env,
        })
    }

    /// Checks, sends, records in history and summarizes. `Err` means the
    /// request was refused or invalid and nothing was sent.
    pub async fn send(&self, p: Prepared, max_body_chars: usize) -> Result<SendResult, String> {
        self.policy
            .check_write(&p.spec, p.collection.as_ref(), p.environment.as_ref())?;
        let trusted = guard::trusted_hosts(self.lib.baseline(), p.environment.as_ref());
        guard::check_destination(&p.spec, &p.vars, &trusted)?;

        let result = self
            .engine
            .send_authorized(&p.spec, &p.vars, &self.tokens, CancellationToken::new())
            .await;

        if let Some(h) = &self.lib.history {
            let outcome = match &result {
                Ok(r) => oxide_storage::Outcome::Response {
                    status: r.status,
                    duration: r.timing.total,
                    size: r.body.len() as u64,
                },
                Err(e) => oxide_storage::Outcome::Failed {
                    error: e.to_string(),
                    duration: Duration::ZERO,
                },
            };
            let env = p.environment.as_ref().map(|e| e.name.as_str());
            if let Err(e) = h.record(&p.spec, env, p.request_id.as_deref(), outcome) {
                tracing::warn!(error = %e, "history entry not recorded");
            }
        }

        let redactor = if self.redact {
            Redactor::new(&p.vars, p.collection.as_ref(), self.tokens.secret_values())
        } else {
            Redactor::default()
        };
        Ok(match result {
            Ok(r) => SendResult::Response(summarize(&r, &redactor, max_body_chars, self.redact)),
            Err(e) => SendResult::Failed(failure(&e, &redactor)),
        })
    }
}

pub fn failure(e: &HttpError, r: &Redactor) -> FailureSummary {
    FailureSummary {
        failed_in: e.phase.label().to_string(),
        error: r.text(&e.title),
        explanation: r.text(&e.explanation),
        hints: e.hints.iter().map(|h| r.text(h)).collect(),
        details: e.chain.iter().map(|h| r.text(h)).collect(),
    }
}

/// Cuts `s` to at most `max` characters; returns whether it was cut.
pub fn truncate(s: &mut String, max: usize) -> bool {
    match s.char_indices().nth(max) {
        Some((ix, _)) => {
            s.truncate(ix);
            true
        }
        None => false,
    }
}

pub fn summarize(
    resp: &HttpResponse,
    r: &Redactor,
    max_body_chars: usize,
    redact: bool,
) -> ResponseSummary {
    let content_type = resp.header("content-type").map(str::to_string);
    let mut notes = Vec::new();
    let kind = detect_kind(content_type.as_deref(), &resp.body);
    let mut body = match kind {
        BodyKind::Empty => String::new(),
        BodyKind::Binary => {
            notes.push(format!(
                "Binary body ({} bytes) not shown.",
                resp.body.len()
            ));
            String::new()
        }
        BodyKind::Json => match serde_json::from_slice::<serde_json::Value>(&resp.body) {
            Ok(mut v) => {
                if redact {
                    r.json(&mut v);
                }
                serde_json::to_string_pretty(&v).unwrap_or_default()
            }
            Err(_) => r.text(&String::from_utf8_lossy(&resp.body)),
        },
        BodyKind::Xml => {
            let text = String::from_utf8_lossy(&resp.body);
            r.text(&oxide_core::format::pretty_xml(&text).unwrap_or_else(|_| text.to_string()))
        }
        _ => r.text(&String::from_utf8_lossy(&resp.body)),
    };
    let mut truncated = truncate(&mut body, max_body_chars);
    if resp.body_truncated {
        truncated = true;
        notes.push(
            "The response was larger than the request's body size limit and was cut off.".into(),
        );
    }
    if truncated {
        notes.push(format!(
            "Body shortened to {max_body_chars} characters (size {} bytes).",
            resp.body.len()
        ));
    }
    if redact && body.contains(guard::REDACTED) {
        notes.push("Secret values and credential fields are shown as ‹redacted›.".into());
    }
    ResponseSummary {
        status: resp.status,
        reason: resp.reason.map(str::to_string),
        http_version: resp.version.clone(),
        time_ms: (resp.timing.total.as_secs_f64() * 100_000.0).round() / 100.0,
        size_bytes: resp.body.len(),
        url: r.text(resp.final_url.as_str()),
        redirects: (!resp.redirects.is_empty()).then_some(resp.redirects.len()),
        headers: resp
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), r.header(k, v)))
            .collect(),
        content_type,
        body,
        body_truncated: truncated,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides() {
        let mut spec = RequestSpec::new(Method::Get, "{{base}}/orders/:id");
        spec.headers.push(KeyValue::new("Accept", "text/plain"));
        let o: Overrides = serde_json::from_value(serde_json::json!({
            "method": "post",
            "path_variables": {"id": "7"},
            "query": {"page": "2"},
            "headers": {"accept": "application/json"},
            "body": {"qty": 1}
        }))
        .unwrap();
        o.apply(&mut spec).unwrap();
        assert_eq!(spec.method, Method::Post);
        assert_eq!(spec.path_vars[0].value, "7");
        assert_eq!(spec.query[0].name, "page");
        assert_eq!(spec.headers.len(), 1);
        assert_eq!(spec.headers[0].value, "application/json");
        assert!(matches!(&spec.body, Body::Json(t) if t.contains("\"qty\": 1")));

        let o: Overrides =
            serde_json::from_value(serde_json::json!({"body": "plain words"})).unwrap();
        o.apply(&mut spec).unwrap();
        assert_eq!(spec.body, Body::Text("plain words".into()));

        let o: Overrides =
            serde_json::from_value(serde_json::json!({"body": {"a": 1}, "body_type": "form"}))
                .unwrap();
        o.apply(&mut spec).unwrap();
        assert_eq!(
            spec.body,
            Body::FormUrlEncoded(vec![KeyValue::new("a", "1")])
        );

        let bad: Result<Overrides, _> =
            serde_json::from_value(serde_json::json!({"file": "/etc/passwd"}));
        assert!(bad.is_err(), "unknown fields are rejected");
        let o: Overrides =
            serde_json::from_value(serde_json::json!({"body": "x", "body_type": "binary"}))
                .unwrap();
        assert!(o.apply(&mut spec).is_err());
    }

    #[test]
    fn truncation_respects_characters() {
        let mut s = "äöü".repeat(3);
        assert!(truncate(&mut s, 4));
        assert_eq!(s, "äöüä");
        let mut short = "ok".to_string();
        assert!(!truncate(&mut short, 4));
    }
}
