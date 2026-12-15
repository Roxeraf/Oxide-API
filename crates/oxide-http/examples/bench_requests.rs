//! Client overhead benchmark: Oxide's engine vs. a plain reqwest client
//! against the same in-process local server (keep-alive, sequential).
//!
//! cargo run --release -p oxide-http --example bench_requests

use std::time::{Duration, Instant};

use axum::{Router, routing::get};
use oxide_core::{Method, RequestSpec, Variables};
use oxide_http::{CancellationToken, EngineConfig, HttpEngine};

const N: usize = 2000;

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

fn report(name: &str, mut v: Vec<Duration>) {
    v.sort();
    println!(
        "| {name} | {:.0} µs | {:.0} µs | {:.0} µs |",
        percentile(&v, 0.5).as_secs_f64() * 1e6,
        percentile(&v, 0.95).as_secs_f64() * 1e6,
        percentile(&v, 0.99).as_secs_f64() * 1e6
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/json",
        get(|| async { axum::Json(serde_json::json!({"ok": true, "n": [1, 2, 3]})) }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let url = format!("http://{addr}/json");

    let plain = reqwest::Client::builder().no_proxy().build().unwrap();
    let engine = HttpEngine::new(EngineConfig {
        use_system_proxy: false,
        ..Default::default()
    });
    let spec = RequestSpec::new(Method::Get, url.clone());
    let vars = Variables::new();

    // Warm up both clients (connection establishment, allocator).
    for _ in 0..200 {
        plain.get(&url).send().await.unwrap().bytes().await.unwrap();
        engine
            .send(&spec, &vars, CancellationToken::new())
            .await
            .unwrap();
    }

    let mut a = Vec::with_capacity(N);
    let mut b = Vec::with_capacity(N);
    // Interleave to share any system noise.
    for _ in 0..N {
        let t = Instant::now();
        plain.get(&url).send().await.unwrap().bytes().await.unwrap();
        a.push(t.elapsed());
        let t = Instant::now();
        engine
            .send(&spec, &vars, CancellationToken::new())
            .await
            .unwrap();
        b.push(t.elapsed());
    }
    println!("{N} sequential GET requests, keep-alive, local server\n");
    println!("| Client | p50 | p95 | p99 |");
    println!("|---|---|---|---|");
    report("reqwest (plain)", a);
    report("oxide-http engine", b);
}
