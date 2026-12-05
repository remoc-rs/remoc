//! Distributed tracing using OpenTelemetry 0.33.
//!
//! This requires the layer of `tracing-opentelemetry` 0.34 to be installed
//! on the tracing subscriber.

use opentelemetry_0_33 as opentelemetry;
use tracing_opentelemetry_0_34 as tracing_opentelemetry;

// The implementation is shared by all OpenTelemetry versions.
#[allow(clippy::duplicate_mod)]
#[path = "provider.rs"]
mod provider;

pub use provider::OpenTelemetry;
