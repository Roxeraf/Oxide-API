//! OAuth 2.0 and file bodies against real local servers (no mocks).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{any, get, post},
};
use oxide_core::{
    Auth, Body, ClientAuthentication, FormField, Method, OAuth2, OAuth2Grant, RequestSpec,
    Variables,
};
use oxide_http::{
    CancellationToken, EngineConfig, FailureKind, HttpEngine, Phase, TokenCache, TokenStatus,
};

fn engine() -> HttpEngine {
    HttpEngine::new(EngineConfig {
        use_system_proxy: false,
        ..EngineConfig::default()
    })
}

#[derive(Default)]
struct Auth2 {
    /// The token the API currently accepts.
    valid: String,
    issued: u32,
    last_basic: Option<String>,
}

type Shared = Arc<Mutex<Auth2>>;

async fn token(
    State(s): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let mut s = s.lock().unwrap();
    s.last_basic = headers
        .get("authorization")
        .map(|v| v.to_str().unwrap().to_string());
    let ok = match form.get("grant_type").map(String::as_str) {
        Some("password") => {
            form.get("username").map(String::as_str) == Some("max")
                && form.get("password").map(String::as_str) == Some("pw")
        }
        Some("client_credentials") => {
            form.get("client_id").map(String::as_str) == Some("app")
                && form.get("client_secret").map(String::as_str) == Some("cs")
        }
        _ => false,
    };
    if !ok {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(
                serde_json::json!({"error": "invalid_grant", "error_description": "Bad credentials"}),
            ),
        );
    }
    s.issued += 1;
    s.valid = format!("T{}", s.issued);
    (
        StatusCode::OK,
        axum::Json(
            serde_json::json!({"access_token": s.valid, "token_type": "Bearer", "expires_in": 3600}),
        ),
    )
}

async fn protected(State(s): State<Shared>, headers: HeaderMap) -> impl IntoResponse {
    let expected = format!("Bearer {}", s.lock().unwrap().valid);
    if headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(expected.as_str()) {
        (StatusCode::OK, "secret data")
    } else {
        (StatusCode::UNAUTHORIZED, "no")
    }
}

async fn echo(headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    let ct = headers
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    format!("{ct}\n{}", String::from_utf8_lossy(&body))
}

async fn spawn(state: Shared) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/auth/login/", post(token))
        .route("/data", get(protected))
        .route("/echo", any(echo))
        .route("/not-oauth", post(|| async { "<html>login</html>" }))
        .with_state(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn password_auth(addr: SocketAddr) -> OAuth2 {
    OAuth2 {
        grant: OAuth2Grant::Password,
        token_url: format!("http://{addr}/auth/login/"),
        client_id: "interface.app".into(),
        username: "{{username}}".into(),
        password: "{{password}}".into(),
        ..OAuth2::default()
    }
}

fn vars(password: &str) -> Variables {
    let mut v = Variables::new();
    v.set("username", "max").set_secret("password", password);
    v
}

#[tokio::test]
async fn password_grant_token_is_fetched_cached_and_renewed_after_401() {
    let state = Shared::default();
    let addr = spawn(state.clone()).await;
    let engine = engine();
    let cache = TokenCache::new();
    let mut spec = RequestSpec::new(Method::Get, format!("http://{addr}/data"));
    spec.auth = Auth::OAuth2(password_auth(addr));

    let r = engine
        .send_authorized(&spec, &vars("pw"), &cache, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"secret data");
    // Postman's default: client credentials as a Basic header (no secret here).
    use base64::Engine as _;
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("interface.app:")
    );
    assert_eq!(
        state.lock().unwrap().last_basic.as_deref(),
        Some(expected.as_str())
    );

    let key = oxide_core::resolve_oauth2(&password_auth(addr), &vars("pw"))
        .unwrap()
        .cache_key();
    assert!(matches!(cache.status(&key), TokenStatus::Valid(Some(_))));

    // Cached: no new token.
    engine
        .send_authorized(&spec, &vars("pw"), &cache, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(state.lock().unwrap().issued, 1);

    // The server revokes the token: the API answers 401, a new token is
    // fetched and the request is sent once more.
    state.lock().unwrap().valid = "revoked".into();
    let r = engine
        .send_authorized(&spec, &vars("pw"), &cache, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(state.lock().unwrap().issued, 2);
}

#[tokio::test]
async fn rejected_credentials_are_explained() {
    let state = Shared::default();
    let addr = spawn(state.clone()).await;
    let mut spec = RequestSpec::new(Method::Get, format!("http://{addr}/data"));
    spec.auth = Auth::OAuth2(password_auth(addr));
    let e = engine()
        .send_authorized(
            &spec,
            &vars("wrong"),
            &TokenCache::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, FailureKind::TokenRejected);
    assert_eq!(e.phase, Phase::Auth);
    assert_eq!(e.title, "Token request rejected (400 invalid_grant)");
    assert!(
        e.explanation.contains("Bad credentials"),
        "{}",
        e.explanation
    );
    assert!(!e.hints.is_empty());
    assert!(
        !e.chain.join(" ").contains("wrong"),
        "the password is not echoed"
    );

    // A URL that is not a token endpoint.
    let mut o = password_auth(addr);
    o.token_url = format!("http://{addr}/not-oauth");
    spec.auth = Auth::OAuth2(o);
    let e = engine()
        .send_authorized(
            &spec,
            &vars("pw"),
            &TokenCache::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.title, "Token response without access_token");

    // Nothing listening: the network error says it happened getting the token.
    let mut o = password_auth(addr);
    o.token_url = "http://127.0.0.1:9/token".into();
    spec.auth = Auth::OAuth2(o);
    let e = engine()
        .send_authorized(
            &spec,
            &vars("pw"),
            &TokenCache::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, FailureKind::ConnectionRefused);
    assert!(e.title.starts_with("Token request:"), "{}", e.title);
}

#[tokio::test]
async fn client_credentials_in_body() {
    let state = Shared::default();
    let addr = spawn(state.clone()).await;
    let mut spec = RequestSpec::new(Method::Get, format!("http://{addr}/data"));
    spec.auth = Auth::OAuth2(OAuth2 {
        grant: OAuth2Grant::ClientCredentials,
        token_url: format!("http://{addr}/auth/login/"),
        client_id: "app".into(),
        client_secret: "cs".into(),
        client_authentication: ClientAuthentication::Body,
        ..OAuth2::default()
    });
    let r = engine()
        .send_authorized(
            &spec,
            &Variables::new(),
            &TokenCache::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(state.lock().unwrap().last_basic, None);
}

#[tokio::test]
async fn binary_and_multipart_file_bodies() {
    let addr = spawn(Shared::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("photo.jpg");
    std::fs::write(&file, b"JPEGDATA").unwrap();
    let mut spec = RequestSpec::new(Method::Post, format!("http://{addr}/echo"));
    spec.body = Body::Binary(file.display().to_string());
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&r.body), "image/jpeg\nJPEGDATA");

    let second = dir.path().join("note.txt");
    std::fs::write(&second, b"SECOND-FILE").unwrap();
    spec.headers.push(oxide_core::KeyValue::new(
        "Content-Type",
        "multipart/form-data",
    ));
    spec.body = Body::Multipart(vec![
        FormField {
            content_type: "application/json".into(),
            ..FormField::text("note", "{}")
        },
        FormField::file("image", file.display().to_string()),
        FormField {
            content_type: "text/csv".into(),
            ..FormField::file("image", second.display().to_string())
        },
    ]);
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&r.body);
    assert!(text.starts_with("multipart/form-data; boundary="), "{text}");
    assert!(text.contains("filename=\"photo.jpg\""), "{text}");
    assert!(text.contains("Content-Type: image/jpeg"), "{text}");
    assert!(text.contains("JPEGDATA"), "{text}");
    assert!(text.contains("filename=\"note.txt\""), "{text}");
    assert!(text.contains("SECOND-FILE"), "{text}");
    assert!(text.contains("Content-Type: application/json"), "{text}");
    assert!(text.contains("Content-Type: text/csv"), "{text}");
    assert_eq!(text.matches("name=\"image\"").count(), 2);

    spec.body = Body::Binary(dir.path().join("missing.bin").display().to_string());
    let e = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(e.kind, FailureKind::FileUnreadable);
}
