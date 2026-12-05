//! OpenTelemetry integration.
//!
//! The provider is implemented once in `provider.rs` and instantiated by a
//! module for each supported OpenTelemetry version.

use std::fmt;

#[cfg(feature = "otel_0_32")]
pub mod otel_0_32;

#[cfg(feature = "otel_0_33")]
pub mod otel_0_33;

/// The OpenTelemetry span context is invalid and thus has no tracing context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidSpanContext;

impl fmt::Display for InvalidSpanContext {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "invalid OpenTelemetry span context")
    }
}

impl std::error::Error for InvalidSpanContext {}
