//! The OpenTelemetry trace of what Lamport does.

use lamport_core::TraceParent;

/// Returns the current span as a trace parent, sampled or not.
///
/// Returns `None` while no OpenTelemetry layer records the span, as when Laravel exports no
/// traces, and without the feature `opentelemetry`.
pub(crate) fn current() -> Option<TraceParent> {
    #[cfg(feature = "opentelemetry")]
    {
        use opentelemetry::trace::TraceContextExt as _;
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;

        let context = tracing::Span::current().context();
        let span = context.span();
        let span = span.span_context();
        // The ids of no span are zeros, which no trace parent has.
        TraceParent::new(format!(
            "00-{}-{}-{:02x}",
            span.trace_id(),
            span.span_id(),
            u8::from(span.is_sampled())
        ))
        .ok()
    }
    #[cfg(not(feature = "opentelemetry"))]
    None
}
