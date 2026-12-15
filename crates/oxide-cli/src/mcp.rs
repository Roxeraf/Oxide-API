//! Model Context Protocol server: JSON-RPC 2.0 over stdio (local agents such
//! as Claude Desktop and Claude Code) or Streamable HTTP (remote connectors
//! such as ChatGPT). Tools only; see [`crate::tools`].

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::tools::Tools;

/// Newest first. The client's version is used if we know it, else the newest.
pub const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Oxide API holds the user's API collections (saved HTTP requests), environments and credentials. \
Typical flow: list_collections → list_requests → get_request (read its documentation and examples) → send_request. \
Credentials and secret variables are filled in by Oxide API and never shown to you; values shown as ‹redacted› are secrets. \
Credentials only go to hosts the saved requests already use. Requests that change data against production are refused \
unless the user allowed it; if a request is refused, tell the user why instead of trying to work around it.";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

pub struct Server {
    pub tools: Tools,
}

fn error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

impl Server {
    /// Handles one line / HTTP body: a message or a batch. `None`: nothing to answer.
    pub async fn handle_text(&self, text: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return Some(error(Value::Null, PARSE_ERROR, format!("parse error: {e}"))),
        };
        match msg {
            Value::Array(items) if items.is_empty() => {
                Some(error(Value::Null, INVALID_REQUEST, "empty batch"))
            }
            Value::Array(items) => {
                let mut out = Vec::new();
                for item in items {
                    out.extend(self.handle(item).await);
                }
                (!out.is_empty()).then_some(Value::Array(out))
            }
            other => self.handle(other).await,
        }
    }

    pub async fn handle(&self, msg: Value) -> Option<Value> {
        let Value::Object(obj) = &msg else {
            return Some(error(
                Value::Null,
                INVALID_REQUEST,
                "message must be an object",
            ));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response to a request we never sent, or garbage.
            return id.map(|id| error(id, INVALID_REQUEST, "missing method"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // Notifications (initialized, cancelled, …) need no answer.
            tracing::debug!(method, "notification");
            return None;
        };
        Some(match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| PROTOCOL_VERSIONS.contains(v))
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                if let Some(client) = params.get("clientInfo") {
                    tracing::info!(client = %client, version, "client connected");
                }
                result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {
                            "name": "oxide-api",
                            "title": "Oxide API",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => result(id, json!({})),
            "tools/list" => result(id, json!({"tools": self.tools.definitions()})),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(error(id, INVALID_PARAMS, "tools/call needs a tool name"));
                };
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                tracing::info!(tool = name, "tool call");
                match self.tools.call(name, args).await {
                    None => error(id, INVALID_PARAMS, format!("unknown tool: {name}")),
                    Some(out) => {
                        let text = serde_json::to_string_pretty(&out.value).unwrap_or_default();
                        let mut r = json!({
                            "content": [{"type": "text", "text": text}],
                            "isError": out.is_error,
                        });
                        if out.value.is_object() {
                            r["structuredContent"] = out.value;
                        }
                        result(id, r)
                    }
                }
            }
            // We offer neither resources nor prompts, but answer politely.
            "resources/list" => result(id, json!({"resources": []})),
            "resources/templates/list" => result(id, json!({"resourceTemplates": []})),
            "prompts/list" => result(id, json!({"prompts": []})),
            other => error(id, METHOD_NOT_FOUND, format!("method not found: {other}")),
        })
    }
}

/// Newline-delimited JSON-RPC on stdin/stdout. Calls run concurrently; logs go to stderr.
pub async fn serve_stdio(server: Arc<Server>) -> std::io::Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = serde_json::to_vec(&v).unwrap_or_default();
            line.push(b'\n');
            if out.write_all(&line).await.is_err() || out.flush().await.is_err() {
                break;
            }
        }
    });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut tasks = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let server = server.clone();
        let tx = tx.clone();
        tasks.spawn(async move {
            if let Some(answer) = server.handle_text(&line).await {
                let _ = tx.send(answer);
            }
        });
        while tasks.try_join_next().is_some() {}
    }
    while tasks.join_next().await.is_some() {}
    drop(tx);
    let _ = writer.await;
    Ok(())
}

struct HttpState {
    server: Arc<Server>,
    /// Required as `Authorization: Bearer …` or as the last path segment.
    token: Option<String>,
    allowed_origins: Vec<String>,
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn origin_allowed(origin: &str, allowed: &[String]) -> bool {
    if allowed
        .iter()
        .any(|a| a == "*" || a.eq_ignore_ascii_case(origin))
    {
        return true;
    }
    url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "[::1]"))
}

async fn mcp_post(
    State(state): State<Arc<HttpState>>,
    path_token: Option<Path<String>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    // Browsers attach Origin; a page on another site must not reach a local
    // server (DNS rebinding). Server-to-server clients send none.
    if let Some(o) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && !origin_allowed(o, &state.allowed_origins)
    {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    if let Some(expected) = &state.token {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let ok = bearer.is_some_and(|b| same(b.trim(), expected))
            || path_token.as_ref().is_some_and(|Path(p)| same(p, expected));
        if !ok {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
                "missing or wrong token",
            )
                .into_response();
        }
    }
    match state.server.handle_text(&body).await {
        Some(answer) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::to_string(&answer).unwrap_or_default(),
        )
            .into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn no_stream() -> Response {
    // No server-initiated messages: GET (SSE stream) and DELETE (session end)
    // are not offered, as the Streamable HTTP transport allows.
    (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST")]).into_response()
}

pub fn http_router(
    server: Arc<Server>,
    token: Option<String>,
    allowed_origins: Vec<String>,
) -> Router {
    let state = Arc::new(HttpState {
        server,
        token,
        allowed_origins,
    });
    Router::new()
        .route(
            "/mcp",
            post(|s, h, b| mcp_post(s, None, h, b))
                .get(no_stream)
                .delete(no_stream),
        )
        .route(
            "/mcp/{token}",
            post(|s, p: Path<String>, h, b| mcp_post(s, Some(p), h, b))
                .get(no_stream)
                .delete(no_stream),
        )
        .with_state(state)
}

pub async fn serve_http(
    server: Arc<Server>,
    addr: SocketAddr,
    token: Option<String>,
    allowed_origins: Vec<String>,
) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    eprintln!("Oxide API MCP server (Streamable HTTP) on http://{local}/mcp");
    if let Some(t) = &token {
        eprintln!("  Send `Authorization: Bearer {t}`,");
        eprintln!("  or, for clients without header settings, use http://{local}/mcp/{t}");
        eprintln!("  Keep this token private: it gives access to your saved requests.");
    } else {
        eprintln!("  No token required (loopback only).");
    }
    axum::serve(listener, http_router(server, token, allowed_origins))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert!(origin_allowed("http://localhost:6274", &[]));
        assert!(origin_allowed("http://127.0.0.1", &[]));
        assert!(!origin_allowed("https://evil.example", &[]));
        assert!(origin_allowed(
            "https://chatgpt.com",
            &["https://chatgpt.com".into()]
        ));
    }

    #[test]
    fn token_compare() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "abcd"));
    }
}
