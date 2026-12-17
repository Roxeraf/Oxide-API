use std::collections::HashMap;

use axum::{
    Form, Json, Router,
    extract::Path,
    http::StatusCode,
    routing::{get, post},
};
use oxide_core::{
    Auth, Method, OAuth2, OAuth2Grant, RequestSpec, Variables,
    collection::{Collection, Item, SavedRequest},
    resolve_oauth2,
    workflow::Workflow,
};
use oxide_http::{CancellationToken, EngineConfig, HttpEngine, TokenCache};
use serde_json::json;

async fn fixture(app: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

fn engine() -> HttpEngine {
    HttpEngine::new(EngineConfig {
        use_system_proxy: false,
        ..Default::default()
    })
}

#[tokio::test]
async fn browser_login_requires_matching_state_and_exchanges_pkce_code() {
    let app = Router::new()
        .route(
            "/token",
            post(|Form(values): Form<HashMap<String, String>>| async move {
                use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
                use sha2::{Digest, Sha256};
                let verifier = values.get("code_verifier").expect("PKCE verifier");
                assert_eq!(
                    values["code"],
                    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
                );
                assert_eq!(values["grant_type"], "authorization_code");
                assert_eq!(values["client_id"], "demo");
                assert!(values["redirect_uri"].ends_with("/callback"));
                Json(json!({"access_token":"sample", "expires_in":120}))
            }),
        )
        .route(
            "/protected",
            get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer sample");
                StatusCode::OK
            }),
        );
    let address = fixture(app).await;
    let callback = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = callback.local_addr().unwrap().port();
    drop(callback);
    let oauth = OAuth2 {
        grant: OAuth2Grant::AuthorizationCodePkce,
        token_url: format!("http://{address}/token"),
        authorization_url: format!("http://{address}/authorize"),
        redirect_url: format!("http://127.0.0.1:{port}/callback"),
        client_id: "demo".into(),
        ..Default::default()
    };
    let config = resolve_oauth2(&oauth, &Variables::new()).unwrap();
    let login = oxide_http::pkce::BrowserLogin::bind(&config).unwrap();
    let query: HashMap<_, _> = login.browser_url().query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    let cancel = CancellationToken::new();
    let task = tokio::spawn(login.completion(cancel.clone()));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let callback_url = config.redirect_url.as_ref().unwrap();
    let mut invalid = callback_url.clone();
    invalid
        .query_pairs_mut()
        .extend_pairs([("state", "incorrect"), ("code", "unused")]);
    let mismatch = client.get(invalid).send().await.unwrap();
    assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
    let mut valid = callback_url.clone();
    valid
        .query_pairs_mut()
        .append_pair("state", &query["state"])
        .append_pair("code", &query["code_challenge"]);
    let success = client.get(valid).send().await.unwrap();
    assert_eq!(success.status(), StatusCode::OK);
    let (code, verifier) = task.await.unwrap().unwrap();
    let engine = engine();
    let tokens = TokenCache::new();
    engine
        .exchange_browser_code(&config, &code, &verifier, &tokens, cancel.clone())
        .await
        .unwrap();
    let mut request = RequestSpec::new(Method::Get, format!("http://{address}/protected"));
    request.auth = Auth::OAuth2(oauth);
    assert_eq!(
        engine
            .send_authorized(&request, &Variables::new(), &tokens, cancel)
            .await
            .unwrap()
            .status,
        200
    );
}

#[tokio::test]
async fn workflow_reuses_json_pointer_and_checks_status_and_value() {
    let address = fixture(
        Router::new()
            .route(
                "/orders",
                post(|| async { (StatusCode::CREATED, Json(json!({"id":1042}))) }),
            )
            .route(
                "/orders/{id}",
                get(|Path(id): Path<u64>| async move {
                    assert_eq!(id, 1042);
                    Json(json!({"id":id,"status":"shipped"}))
                }),
            ),
    )
    .await;
    let mut collection = Collection::new("Shop");
    collection.items = vec![
        Item::Request(SavedRequest::new(
            "Create",
            RequestSpec::new(Method::Post, format!("http://{address}/orders")),
        )),
        Item::Request(SavedRequest::new(
            "Read",
            RequestSpec::new(
                Method::Get,
                format!("http://{address}/orders/{{{{order_id}}}}"),
            ),
        )),
    ];
    let run = |status| {
        Workflow::parse(&json!({"steps":[
        {"collection":"Shop","request":"Create","status":201,"capture":{"order_id":"/id"}},
        {"collection":"Shop","request":"Read","status":status,"equals":{"/status":"shipped"}}
    ]}).to_string()).unwrap().prepare(std::slice::from_ref(&collection), None).unwrap()
    };
    let engine = engine();
    let cache = TokenCache::new();
    let good = oxide_http::workflow::run(
        run(200),
        &engine,
        &cache,
        CancellationToken::new(),
        |_, _| Ok(()),
    )
    .await;
    assert!(good.passed, "{good:?}");
    let bad = oxide_http::workflow::run(
        run(404),
        &engine,
        &cache,
        CancellationToken::new(),
        |_, _| Ok(()),
    )
    .await;
    assert!(!bad.passed);
    assert_eq!(bad.steps[1].status, Some(200));
}
