//! End-to-end tests against real local servers (no mocks).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::{
    Router,
    body::Bytes,
    extract::Path,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect},
    routing::{any, get},
};
use oxide_core::{Auth, Body, KeyValue, Method, RequestSpec, Variables};
use oxide_http::{CancellationToken, EngineConfig, FailureKind, HttpEngine, Phase};

fn engine() -> HttpEngine {
    // Tests must not depend on the machine's proxy configuration.
    HttpEngine::new(EngineConfig {
        use_system_proxy: false,
        ..EngineConfig::default()
    })
}

async fn echo(method: axum::http::Method, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    let hdrs: serde_json::Map<String, serde_json::Value> = headers
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").into()))
        .collect();
    axum::Json(serde_json::json!({
        "method": method.as_str(),
        "headers": hdrs,
        "body": String::from_utf8_lossy(&body),
    }))
}

async fn spawn_server(other_origin: Option<SocketAddr>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app =
        Router::new()
            .route(
                "/json",
                get(|| async { axum::Json(serde_json::json!({"ok": true, "n": [1, 2, 3]})) }),
            )
            .route("/echo", any(echo))
            .route("/account/echo", any(echo))
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    "late"
                }),
            )
            .route(
                "/status/{code}",
                get(|Path(code): Path<u16>| async move {
                    (StatusCode::from_u16(code).unwrap(), "status")
                }),
            )
            .route(
                "/big/{n}",
                get(|Path(n): Path<usize>| async move { vec![b'x'; n] }),
            )
            .route(
                "/redirect/{n}",
                any(|Path(n): Path<u32>| async move {
                    if n == 0 {
                        Redirect::temporary("/echo")
                    } else {
                        Redirect::temporary(&format!("/redirect/{}", n - 1))
                    }
                }),
            )
            .route("/see-other", any(|| async { Redirect::to("/echo") }))
            .route("/loop", get(|| async { Redirect::temporary("/loop") }))
            .route(
                "/cross",
                get(move || async move {
                    let target = other_origin
                        .map(|a| format!("http://{a}/echo"))
                        .unwrap_or_default();
                    (StatusCode::FOUND, [(header::LOCATION, target)])
                }),
            );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn get_req(url: String) -> RequestSpec {
    RequestSpec::new(Method::Get, url)
}

#[tokio::test]
async fn session_cookie_survives_redirects_and_stays_with_its_origin() {
    let foreign = spawn_server(None).await;
    let app = Router::new()
        .route(
            "/login",
            get(|| async {
                (
                    StatusCode::FOUND,
                    [
                        (header::LOCATION, "/account/me"),
                        (
                            header::SET_COOKIE,
                            "session=fixture; Path=/account; HttpOnly",
                        ),
                    ],
                )
            }),
        )
        .route(
            "/account/me",
            get(|headers: HeaderMap| async move {
                if headers
                    .get(header::COOKIE)
                    .is_some_and(|value| value == "session=fixture")
                {
                    StatusCode::OK
                } else {
                    StatusCode::UNAUTHORIZED
                }
            }),
        )
        .route("/echo", get(echo))
        .route(
            "/account/cross",
            get(move || async move {
                (
                    StatusCode::FOUND,
                    [(header::LOCATION, format!("http://{foreign}/account/echo"))],
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let session = HttpEngine::with_session_cookies(EngineConfig {
        use_system_proxy: false,
        ..EngineConfig::default()
    });
    let send = async |path: &str| {
        session
            .send(
                &get_req(format!("http://{addr}{path}")),
                &Variables::new(),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    };
    assert_eq!(send("/login").await.status, 200);
    assert_eq!(send("/account/me").await.status, 200);
    for path in ["/echo", "/account/cross"] {
        let response = send(path).await;
        let echoed: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert!(echoed["headers"]["cookie"].is_null());
    }
    let stateless = engine()
        .send(
            &get_req(format!("http://{addr}/login")),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(stateless.status, 401);
    session.clear_session_cookies();
    assert_eq!(send("/account/me").await.status, 401);
}

#[tokio::test]
async fn get_json_with_measured_phases() {
    let addr = spawn_server(None).await;
    let engine = engine();
    // "localhost" goes through our resolver, so DNS is measured.
    let url = format!("http://localhost:{}/json", addr.port());
    let r = engine
        .send(
            &get_req(url.clone()),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.reason, Some("OK"));
    assert_eq!(r.header("content-type"), Some("application/json"));
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["ok"], true);
    assert!(r.timing.dns.is_some(), "dns should be measured");
    assert!(r.timing.connect.is_some(), "connect should be measured");
    assert!(!r.timing.connection_reused);
    assert!(r.timing.total >= r.timing.time_to_headers);
    assert!(r.remote_addr.is_some());
    assert_eq!(r.tls_version, None);

    // Second request reuses the pooled connection: no DNS, no connect.
    let r2 = engine
        .send(&get_req(url), &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert!(r2.timing.connection_reused);
    assert_eq!(r2.timing.dns, None);
    assert_eq!(r2.timing.connect, None);
}

#[tokio::test]
async fn ip_literal_skips_dns() {
    let addr = spawn_server(None).await;
    let r = engine()
        .send(
            &get_req(format!("http://{addr}/json")),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(r.timing.dns, None);
    assert!(r.timing.connect.is_some());
}

#[tokio::test]
async fn post_json_with_variables_and_auth() {
    let addr = spawn_server(None).await;
    let mut vars = Variables::new();
    vars.set("base_url", format!("http://{addr}"))
        .set_secret("token", "abc123");
    let mut spec = RequestSpec::new(Method::Post, "{{base_url}}/echo");
    spec.headers.push(KeyValue::new("X-Trace", "t-1"));
    spec.auth = Auth::Bearer {
        token: "{{token}}".into(),
    };
    spec.body = Body::Json(r#"{"name":"oxide"}"#.into());
    let r = engine()
        .send(&spec, &vars, CancellationToken::new())
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["method"], "POST");
    assert_eq!(v["body"], r#"{"name":"oxide"}"#);
    assert_eq!(v["headers"]["content-type"], "application/json");
    assert_eq!(v["headers"]["authorization"], "Bearer abc123");
    assert_eq!(v["headers"]["x-trace"], "t-1");
    assert!(
        v["headers"]["user-agent"]
            .as_str()
            .unwrap()
            .starts_with("OxideAPI/")
    );
}

#[tokio::test]
async fn custom_method_and_head() {
    let addr = spawn_server(None).await;
    let spec = RequestSpec::new(
        Method::Custom("PURGE".into()),
        format!("http://{addr}/echo"),
    );
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["method"], "PURGE");

    let spec = RequestSpec::new(Method::Head, format!("http://{addr}/json"));
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
}

#[tokio::test]
async fn non_2xx_is_a_response_not_an_error() {
    let addr = spawn_server(None).await;
    let r = engine()
        .send(
            &get_req(format!("http://{addr}/status/503")),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 503);
    assert_eq!(r.reason, Some("Service Unavailable"));
}

#[tokio::test]
async fn cancellation_is_prompt() {
    let addr = spawn_server(None).await;
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        c2.cancel();
    });
    let t = Instant::now();
    let err = engine()
        .send(
            &get_req(format!("http://{addr}/slow")),
            &Variables::new(),
            cancel,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::Cancelled);
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn timeout_while_waiting_for_response() {
    let addr = spawn_server(None).await;
    let mut spec = get_req(format!("http://{addr}/slow"));
    spec.settings.timeout = Duration::from_millis(200);
    let t = Instant::now();
    let err = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::Timeout);
    assert_eq!(err.phase, Phase::Response);
    assert!(
        err.connect.is_some(),
        "connection was established before the timeout"
    );
    assert!(t.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn connection_refused() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let err = engine()
        .send(
            &get_req(format!("http://{addr}/")),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::ConnectionRefused, "{err:?}");
    assert_eq!(err.phase, Phase::Connect);
    assert!(!err.hints.is_empty());
}

#[tokio::test]
async fn dns_failure() {
    // RFC 6761: .invalid never resolves.
    let err = engine()
        .send(
            &get_req("http://oxide-test.invalid/".into()),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::DnsResolution, "{err:?}");
    assert_eq!(err.phase, Phase::Dns);
}

#[tokio::test]
async fn unresolved_variables_fail_before_network() {
    let err = engine()
        .send(
            &get_req("{{base_url}}/x".into()),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::InvalidRequest);
    assert_eq!(err.phase, Phase::UrlValidation);
    assert!(err.explanation.contains("{{base_url}}"));
}

#[tokio::test]
async fn redirects_are_followed_and_recorded() {
    let addr = spawn_server(None).await;
    let mut spec = RequestSpec::new(Method::Post, format!("http://{addr}/redirect/2"));
    spec.body = Body::Text("payload".into());
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.redirects.len(), 3);
    assert!(r.redirects.iter().all(|h| h.status == 307));
    assert_eq!(r.final_url.path(), "/echo");
    // 307 keeps method and body.
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["method"], "POST");
    assert_eq!(v["body"], "payload");
}

#[tokio::test]
async fn see_other_switches_to_get() {
    let addr = spawn_server(None).await;
    let mut spec = RequestSpec::new(Method::Post, format!("http://{addr}/see-other"));
    spec.body = Body::Json("{}".into());
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["method"], "GET");
    assert_eq!(v["body"], "");
    assert!(v["headers"].get("content-type").is_none());
}

#[tokio::test]
async fn credentials_are_not_forwarded_cross_origin() {
    let other = spawn_server(None).await;
    let addr = spawn_server(Some(other)).await;
    let mut spec = get_req(format!("http://{addr}/cross"));
    spec.auth = Auth::Bearer {
        token: "secret".into(),
    };
    spec.headers.push(KeyValue::new("X-Keep", "1"));
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert!(v["headers"].get("authorization").is_none());
    assert_eq!(v["headers"]["x-keep"], "1");
}

#[tokio::test]
async fn redirect_loop_is_bounded() {
    let addr = spawn_server(None).await;
    let mut spec = get_req(format!("http://{addr}/loop"));
    spec.settings.max_redirects = 5;
    let err = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind, FailureKind::TooManyRedirects);
}

#[tokio::test]
async fn redirects_can_be_disabled() {
    let addr = spawn_server(None).await;
    let mut spec = get_req(format!("http://{addr}/redirect/0"));
    spec.settings.follow_redirects = false;
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, 307);
    assert!(r.redirects.is_empty());
}

#[tokio::test]
async fn body_limit_truncates() {
    let addr = spawn_server(None).await;
    let mut spec = get_req(format!("http://{addr}/big/100000"));
    spec.settings.max_body_bytes = 1000;
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert!(r.body_truncated);
    assert_eq!(r.body.len(), 1000);

    spec.settings.max_body_bytes = 100_000;
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert!(!r.body_truncated);
    assert_eq!(r.body.len(), 100_000);
}

#[tokio::test]
async fn large_body_10mb() {
    let addr = spawn_server(None).await;
    let r = engine()
        .send(
            &get_req(format!("http://{addr}/big/10485760")),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(r.body.len(), 10 * 1024 * 1024);
}

// --- TLS -------------------------------------------------------------------

/// A TLS server with a self-signed certificate for `localhost` that answers
/// every request with a fixed HTTP/1.1 response.
async fn spawn_tls_server() -> SocketAddr {
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let der = cert.cert.der().clone();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der], key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let mut buf = [0u8; 4096];
                    let _ = tls.read(&mut buf).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn self_signed_certificate_is_rejected_by_default() {
    let addr = spawn_tls_server().await;
    let err = engine()
        .send(
            &get_req(format!("https://localhost:{}/", addr.port())),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.phase, Phase::Tls, "{err:?}");
    assert_eq!(err.kind, FailureKind::TlsUnknownIssuer, "{err:?}");
}

#[tokio::test]
async fn verification_can_be_disabled_explicitly() {
    let addr = spawn_tls_server().await;
    let mut spec = get_req(format!("https://localhost:{}/", addr.port()));
    spec.settings.verify_tls = false;
    let r = engine()
        .send(&spec, &Variables::new(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"ok");
    assert!(r.tls_version.is_some());
}

#[tokio::test]
async fn https_to_plain_http_port() {
    let addr = spawn_server(None).await;
    let err = engine()
        .send(
            &get_req(format!("https://localhost:{}/json", addr.port())),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.phase, Phase::Tls, "{err:?}");
    assert_eq!(err.kind, FailureKind::TlsNotTlsServer, "{err:?}");
    assert!(err.dns.is_some(), "DNS for localhost was measured");
}

#[tokio::test]
async fn plain_http_to_tls_port() {
    let addr = spawn_tls_server().await;
    let err = engine()
        .send(
            &get_req(format!("http://localhost:{}/", addr.port())),
            &Variables::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err.kind,
            FailureKind::ConnectionClosed | FailureKind::Protocol | FailureKind::ConnectionReset
        ),
        "{err:?}"
    );
}
