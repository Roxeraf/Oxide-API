//! Per-request measurement of connection phases.
//!
//! reqwest does not expose phase timings, so we observe them from the inside:
//! a DNS resolver wrapper and a connector layer write into a recorder that is
//! installed as a tokio task-local around each request. A connection that is
//! reused from the pool never calls either hook, which is how we know it was
//! reused. Only values that were actually observed are reported.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

#[derive(Clone, Debug, Default)]
pub(crate) struct Observed {
    pub dns: Option<Duration>,
    pub dns_addrs: Vec<SocketAddr>,
    pub dns_failed: bool,
    /// TCP connect plus TLS handshake (and proxy CONNECT, if any), including DNS.
    pub connect: Option<Duration>,
    pub connect_started: bool,
    pub connect_failed: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Recorder(Arc<Mutex<Observed>>);

impl Recorder {
    pub fn snapshot(&self) -> Observed {
        self.0.lock().map(|o| o.clone()).unwrap_or_default()
    }
}

tokio::task_local! {
    static CURRENT: Recorder;
}

/// Runs `fut` with `recorder` receiving phase observations.
pub(crate) async fn observe<F: Future>(recorder: Recorder, fut: F) -> F::Output {
    CURRENT.scope(recorder, fut).await
}

/// A DNS failure, kept as a distinct type so classification does not depend
/// on error message text.
#[derive(Debug, thiserror::Error)]
#[error("DNS lookup for {host} failed: {source}")]
pub struct DnsError {
    pub host: String,
    #[source]
    pub source: std::io::Error,
}

/// System resolver (getaddrinfo via tokio's blocking pool) with timing.
pub(crate) struct TimedResolver;

impl Resolve for TimedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        // Capture the recorder now: the returned future is polled inside the
        // request task, but be explicit rather than rely on that.
        let recorder = CURRENT.try_with(Recorder::clone).ok();
        Box::pin(async move {
            let started = Instant::now();
            let result = tokio::net::lookup_host((host.as_str(), 0)).await;
            let elapsed = started.elapsed();
            let result = result.map(|addrs| addrs.collect::<Vec<SocketAddr>>());
            if let Some(r) = recorder
                && let Ok(mut o) = r.0.lock()
            {
                o.dns = Some(elapsed);
                o.dns_failed = result.is_err();
                if let Ok(addrs) = &result {
                    o.dns_addrs = addrs.clone();
                }
            }
            match result {
                Ok(addrs) => Ok(Box::new(addrs.into_iter()) as Addrs),
                Err(source) => Err(Box::new(DnsError { host, source }) as _),
            }
        })
    }
}

/// Tower layer timing the whole connector (DNS + TCP + TLS).
#[derive(Clone, Copy)]
pub(crate) struct ConnectTimingLayer;

impl<S> tower_layer::Layer<S> for ConnectTimingLayer {
    type Service = ConnectTiming<S>;
    fn layer(&self, inner: S) -> Self::Service {
        ConnectTiming(inner)
    }
}

#[derive(Clone)]
pub(crate) struct ConnectTiming<S>(S);

impl<S, R> tower_service::Service<R> for ConnectTiming<S>
where
    S: tower_service::Service<R>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, req: R) -> Self::Future {
        let recorder = CURRENT.try_with(Recorder::clone).ok();
        if let Some(r) = &recorder
            && let Ok(mut o) = r.0.lock()
        {
            o.connect_started = true;
        }
        let fut = self.0.call(req);
        Box::pin(async move {
            let started = Instant::now();
            let result = fut.await;
            if let Some(r) = recorder
                && let Ok(mut o) = r.0.lock()
            {
                o.connect = Some(started.elapsed());
                o.connect_failed = result.is_err();
            }
            result
        })
    }
}
