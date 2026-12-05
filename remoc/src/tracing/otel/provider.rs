// OpenTelemetry tracing provider.
//
// This is included by the module of each supported OpenTelemetry version,
// which provides the `opentelemetry` and `tracing_opentelemetry` crates
// of that version.

use tracing::Span;

use super::{opentelemetry, tracing_opentelemetry::OpenTelemetrySpanExt};
use crate::tracing::{InvalidSpanContext, TracingContext, TracingProvider};
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};

impl TryFrom<&SpanContext> for TracingContext {
    type Error = InvalidSpanContext;

    /// Converts an OpenTelemetry span context into a tracing context.
    fn try_from(span_context: &SpanContext) -> Result<Self, Self::Error> {
        if !span_context.is_valid() {
            return Err(InvalidSpanContext);
        }

        Ok(Self {
            trace_id: u128::from_be_bytes(span_context.trace_id().to_bytes()),
            span_id: u64::from_be_bytes(span_context.span_id().to_bytes()),
            flags: span_context.trace_flags().to_u8(),
        })
    }
}

impl From<TracingContext> for SpanContext {
    /// Converts the tracing context into the OpenTelemetry span context
    /// of a remote span.
    fn from(context: TracingContext) -> Self {
        SpanContext::new(
            TraceId::from_bytes(context.trace_id.to_be_bytes()),
            SpanId::from_bytes(context.span_id.to_be_bytes()),
            TraceFlags::new(context.flags),
            true,
            TraceState::default(),
        )
    }
}

/// Tracing provider that uses the OpenTelemetry context of spans.
///
/// This requires an OpenTelemetry layer of the matching version of
/// `tracing-opentelemetry` to be installed on the tracing subscriber.
/// It yields no context for spans that have no valid OpenTelemetry context.
///
/// The provider is inactive while the current span has no valid
/// OpenTelemetry context, since then either no OpenTelemetry layer is
/// installed or the span is not traced, and thus the spans of calls
/// made within it cannot be linked into a distributed trace.
/// It is active when there is no current span, since a call made
/// outside of any span starts a new trace.
pub struct OpenTelemetry;

impl TracingProvider for OpenTelemetry {
    fn is_active(&self) -> bool {
        let current = Span::current();
        current.is_none() || self.context_of(&current).is_some()
    }

    fn context_of(&self, span: &Span) -> Option<TracingContext> {
        let cx = span.context();
        let span_ref = cx.span();
        TracingContext::try_from(span_ref.span_context()).ok()
    }

    fn attach_parent(&self, context: &TracingContext, span: &Span) -> bool {
        if !context.has_trace() {
            return false;
        }

        let cx = opentelemetry::Context::new().with_remote_span_context(SpanContext::from(*context));
        span.set_parent(cx).is_ok()
    }
}
