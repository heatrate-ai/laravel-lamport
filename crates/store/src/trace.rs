//! The OpenTelemetry trace of what Lamport does, as W3C Trace Context.
//!
//! Without the feature `opentelemetry` there is none, as while Laravel exports no traces.

use lamport_core::TraceContext;
use tracing::Span;

/// Returns the current span and its trace, sampled or not, or `None` if no trace has it.
///
/// A client writes the trace's `tracestate`, so one longer than 512 bytes is left out.
#[must_use]
pub fn current() -> Option<TraceContext> {
    #[cfg(feature = "opentelemetry")]
    return propagation::of(&Span::current());
    #[cfg(not(feature = "opentelemetry"))]
    None
}

/// Makes `span`, not entered yet, a child of the span `trace` names, if there is one.
pub fn continue_from(span: &Span, trace: Option<&TraceContext>) {
    #[cfg(feature = "opentelemetry")]
    if let Some(trace) = trace {
        propagation::continue_from(span, trace);
    }
    #[cfg(not(feature = "opentelemetry"))]
    let _ = (span, trace);
}

/// Returns a span beneath which nothing is traced: run in it how a worker looks for work.
///
/// Laravel does the same for its queue workers. A span that continues a trace of its own, or that
/// names another parent, is traced again.
#[must_use]
pub fn untraced() -> Span {
    #[cfg(feature = "opentelemetry")]
    return propagation::untraced();
    #[cfg(not(feature = "opentelemetry"))]
    Span::none()
}

/// What Laravel does for its queued jobs, whose helpers are private to it.
#[cfg(feature = "opentelemetry")]
mod propagation {
    use std::collections::HashMap;

    use lamport_core::{TraceContext, TraceParent};
    use opentelemetry::Context;
    use opentelemetry::propagation::TextMapPropagator as _;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use tracing::Span;
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;

    const PARENT: &str = "traceparent";
    const STATE: &str = "tracestate";

    /// The longest `tracestate` kept, in bytes: what W3C Trace Context asks every tool to pass on.
    // ponytail: a longer one is left out whole; drop its last members instead, as the standard
    // suggests, if a vendor's tool ever needs the first ones.
    const MAX_STATE_BYTES: usize = 512;

    pub(super) fn of(span: &Span) -> Option<TraceContext> {
        let mut fields = HashMap::new();
        // Writes nothing for a span without a trace.
        TraceContextPropagator::new().inject_context(&span.context(), &mut fields);
        Some(TraceContext {
            parent: TraceParent::new(fields.remove(PARENT)?).ok()?,
            state: fields
                .remove(STATE)
                .filter(|state| !state.is_empty() && state.len() <= MAX_STATE_BYTES),
        })
    }

    pub(super) fn continue_from(span: &Span, trace: &TraceContext) {
        let mut fields = HashMap::from([(PARENT.to_owned(), trace.parent.to_string())]);
        if let Some(state) = &trace.state {
            fields.insert(STATE.to_owned(), state.clone());
        }
        // Fails only for a span no layer exports, which has no trace to continue.
        let _ = span.set_parent(TraceContextPropagator::new().extract(&fields));
    }

    pub(super) fn untraced() -> Span {
        // Laravel leaves spans of this target out of its log lines.
        let span = tracing::debug_span!(target: "laravel::untraced", "untraced");
        // Fails only for a span no layer exports, beneath which nothing is traced anyway.
        let _ = span.set_parent(Context::new().with_telemetry_suppressed());
        span
    }
}
