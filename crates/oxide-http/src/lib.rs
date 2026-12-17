//! Oxide API HTTP engine: executes [`oxide_core::ResolvedRequest`]s with
//! cancellation, timeouts, redirect tracking, body size limits, measured
//! connection phases and deterministic failure classification.
//!
//! The engine is UI-independent and runs on any tokio runtime.

// `HttpError` is deliberately rich (explanation, hints, error chain) and only
// produced on the failure path, so its size does not matter.
#![allow(clippy::result_large_err)]

mod engine;
mod error;
mod files;
mod oauth2;
pub mod pkce;
mod probe;

pub use engine::{EngineConfig, HttpEngine, HttpResponse, RedirectHop, Timing};
pub use error::{FailureKind, HttpError, Phase};
pub use oauth2::{AccessToken, TokenCache, TokenStatus};
pub use probe::DnsError;
pub use tokio_util::sync::CancellationToken;

pub mod workflow;
