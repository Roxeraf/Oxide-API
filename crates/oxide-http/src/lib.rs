//! Oxide API HTTP engine: executes [`oxide_core::ResolvedRequest`]s with
//! cancellation, timeouts, redirect tracking, body size limits, measured
//! connection phases and deterministic failure classification.
//!
//! The engine is UI-independent and runs on any tokio runtime.

mod engine;
mod error;
mod probe;

pub use engine::{EngineConfig, HttpEngine, HttpResponse, RedirectHop, Timing};
pub use error::{FailureKind, HttpError, Phase};
pub use probe::DnsError;
pub use tokio_util::sync::CancellationToken;
