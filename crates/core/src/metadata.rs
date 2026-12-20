//! What the store keeps about an event beside its data: who caused it, and what led to it.

use std::fmt;

use crate::names::{Actor, CommandName, CorrelationId};
use crate::{CommandId, Error, Result};

/// Who caused an event, the request it came from, and what led to it.
///
/// The events of one append share it. Each field is `None` where Lamport knows nothing: an event
/// appended outside a request, for example, has no actor and no correlation.
///
/// It is for the record, not for decisions: a command decides on its own fields and on the events
/// it reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Who sent the request, or `None` if it was anonymous.
    pub actor: Option<Actor>,
    /// The id of the request the event came from.
    pub correlation: Option<CorrelationId>,
    /// The command that appended the event.
    pub causation: Option<Causation>,
    /// The OpenTelemetry span that appended the event, sampled or not.
    ///
    /// It is `None` without the feature `opentelemetry`, and while Laravel exports no traces. A
    /// client can choose the id of its trace, so decide nothing on it.
    pub trace: Option<TraceParent>,
}

/// The command that appended an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Causation {
    /// The command's name.
    pub command: CommandName,
    /// The inbox's identifier for the command, if a worker ran it.
    pub id: Option<CommandId>,
}

/// A span of a trace, as the W3C `traceparent` header names it.
///
/// It holds the trace's id, the span's id, and whether the trace is sampled:
/// `00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TraceParent(String);

impl TraceParent {
    /// Returns the trace parent `value`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `value` is not a `traceparent` of version `00`.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        let parts: Vec<&str> = value.split('-').collect();
        let valid = match parts[..] {
            [version, trace, span, flags] => version == "00" && is_id(trace, 32) && is_id(span, 16) && is_hex(flags, 2),
            _ => false,
        };
        if valid {
            Ok(Self(value))
        } else {
            Err(Error::Invalid(
                "a trace parent must be a W3C `traceparent` of version 00".to_owned(),
            ))
        }
    }

    /// Returns the trace parent as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Returns whether `text` is `length` lowercase hexadecimal digits.
fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns whether `text` is an id of `length` hexadecimal digits: one of zeros alone names nothing.
fn is_id(text: &str, length: usize) -> bool {
    is_hex(text, length) && text.bytes().any(|byte| byte != b'0')
}

impl fmt::Display for TraceParent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The trace a durable command was submitted in, which each of its attempts continues.
///
/// It has the fields of W3C Trace Context that a queued job of Laravel's carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceContext {
    /// The span the command was submitted in.
    pub parent: TraceParent,
    /// The W3C `tracestate`: what the tracing vendors add to the trace, if they do.
    ///
    /// [`submit`] leaves out one longer than 512 bytes, since a client can write it.
    ///
    /// [`submit`]: https://docs.rs/laravel-lamport/latest/lamport/fn.submit.html
    pub state: Option<String>,
}
