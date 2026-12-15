//! Local HTTP server for manual UI testing and benchmarks.
//!
//! cargo run -p oxide-http --example test_server -- [port]
//!
//! Endpoints:
//!   GET  /json                 small JSON object
//!   ANY  /echo                 echoes method, headers and body as JSON
//!   GET  /slow/{ms}            responds after a delay
//!   GET  /status/{code}        responds with the given status
//!   GET  /json-large/{n}       JSON array with n objects (~150 bytes each)
//!   GET  /bytes/{n}            n bytes of text
//!   GET  /redirect/{n}         n redirects, then /json
//!   GET  /xml                  small XML document
//!   POST /oauth/token          OAuth 2.0 token endpoint (form): grant_type=password
//!                              with demo / demo-pass, or client_credentials with
//!                              demo-client / demo-secret; tokens live 120 s
//!   GET  /protected            JSON with a valid `Authorization: Bearer` token, else 401

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Form, Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
};

/// Issued tokens and when they expire.
type Tokens = Arc<Mutex<HashMap<String, Instant>>>;

const TOKEN_LIFETIME: Duration = Duration::from_secs(120);

async fn token(State(tokens): State<Tokens>, Form(f): Form<HashMap<String, String>>) -> Response {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("");
    let ok = match get("grant_type") {
        "password" => get("username") == "demo" && get("password") == "demo-pass",
        "client_credentials" => {
            get("client_id") == "demo-client" && get("client_secret") == "demo-secret"
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "unsupported_grant_type"})),
            )
                .into_response();
        }
    };
    if !ok {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid_grant", "error_description": "wrong credentials"})),
        )
            .into_response();
    }
    let mut map = tokens.lock().unwrap();
    let value = format!("demo-token-{}", map.len() + 1);
    map.insert(value.clone(), Instant::now() + TOKEN_LIFETIME);
    Json(serde_json::json!({
        "access_token": value,
        "token_type": "Bearer",
        "expires_in": TOKEN_LIFETIME.as_secs(),
    }))
    .into_response()
}

async fn protected(State(tokens): State<Tokens>, headers: HeaderMap) -> Response {
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let valid = presented.is_some_and(|t| {
        tokens
            .lock()
            .unwrap()
            .get(t)
            .is_some_and(|until| Instant::now() < *until)
    });
    if valid {
        Json(serde_json::json!({"orders": [{"id": 1042, "status": "shipped"}]})).into_response()
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(serde_json::json!({"error": "invalid_token"})),
        )
            .into_response()
    }
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(8787);
    let app = Router::new()
        .route("/json", get(|| async {
            axum::Json(serde_json::json!({
                "id": 1042, "status": "shipped", "total": 129.90, "currency": "EUR",
                "customer": {"name": "Ada Lovelace", "email": "ada@example.com"},
                "items": [{"sku": "OX-1", "qty": 2}, {"sku": "OX-7", "qty": 1}],
                "tags": [], "meta": {}
            }))
        }))
        .route("/echo", any(|m: axum::http::Method, h: HeaderMap, b: Bytes| async move {
            let headers: serde_json::Map<String, serde_json::Value> =
                h.iter().map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").into())).collect();
            axum::Json(serde_json::json!({"method": m.as_str(), "headers": headers, "body": String::from_utf8_lossy(&b)}))
        }))
        .route("/slow/{ms}", get(|Path(ms): Path<u64>| async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            axum::Json(serde_json::json!({"waited_ms": ms}))
        }))
        .route("/status/{code}", get(|Path(code): Path<u16>| async move {
            (StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), axum::Json(serde_json::json!({"status": code})))
        }))
        .route("/json-large/{n}", get(|Path(n): Path<usize>| async move {
            let mut s = String::with_capacity(n * 160 + 2);
            s.push('[');
            for i in 0..n {
                if i > 0 { s.push(','); }
                s.push_str(&format!(
                    r#"{{"id":{i},"name":"item-{i}","price":{}.{:02},"active":{},"tags":["a","b"],"nested":{{"x":{i},"y":null}}}}"#,
                    i % 1000, i % 100, i % 2 == 0
                ));
            }
            s.push(']');
            ([(header::CONTENT_TYPE, "application/json")], s)
        }))
        .route("/bytes/{n}", get(|Path(n): Path<usize>| async move {
            let line = b"The quick brown fox jumps over the lazy dog 0123456789\n";
            let body: Vec<u8> = line.iter().copied().cycle().take(n).collect();
            ([(header::CONTENT_TYPE, "text/plain")], body)
        }))
        .route("/redirect/{n}", get(|Path(n): Path<u32>| async move {
            if n == 0 { Redirect::to("/json") } else { Redirect::to(&format!("/redirect/{}", n - 1)) }
        }))
        .route("/xml", get(|| async {
            ([(header::CONTENT_TYPE, "application/xml")], "<?xml version=\"1.0\" encoding=\"UTF-8\"?><order id=\"1042\"><status>shipped</status><customer><name>Ada Lovelace</name><email>ada@example.com</email></customer><items><item sku=\"OX-1\" qty=\"2\"/><item sku=\"OX-7\" qty=\"1\"/></items><note><![CDATA[Leave at <door>]]></note><total currency=\"EUR\">129.90</total></order>")
        }));
    let tokens: Tokens = Arc::default();
    let app = app.merge(
        Router::new()
            .route("/oauth/token", post(token))
            .route("/protected", get(protected))
            .with_state(tokens),
    );
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    eprintln!("test server on http://127.0.0.1:{port}");
    axum::serve(listener, app).await.unwrap();
}
