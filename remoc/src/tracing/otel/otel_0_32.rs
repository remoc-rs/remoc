//! Distributed tracing using OpenTelemetry 0.32.
//!
//! This requires the layer of `tracing-opentelemetry` 0.33 to be installed
//! on the tracing subscriber.

use opentelemetry_0_32 as opentelemetry;
use tracing_opentelemetry_0_33 as tracing_opentelemetry;

// The implementation is shared by all OpenTelemetry versions.
#[allow(clippy::duplicate_mod)]
#[path = "provider.rs"]
mod provider;

pub use provider::OpenTelemetry;
