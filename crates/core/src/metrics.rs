//! The names of the metrics Lamport records, through the `metrics` crate's facade.
//!
//! Lamport records them and the application exports them: install a recorder, such as
//! `metrics-exporter-prometheus`, at startup. Without one, recording costs nothing. Every label
//! takes one of a bounded set of values: a declared context, a registered processor, or an
//! outcome.

/// Histogram: the seconds each `Store::append` took, recorded when it returns.
///
/// Its count under `outcome="conflict"` is how many appends' conditions failed, each one a
/// command that read stale state and runs again.
///
/// | Label | Description |
/// | --- | --- |
/// | `context` | The context appended to. |
/// | `outcome` | `appended`, `conflict` if the condition failed, or `failed` for any other error. |
pub const APPEND_DURATION_SECONDS: &str = "lamport_append_duration_seconds";

/// Gauge: how many events a processor is behind, recorded after each batch it applies.
///
/// The events between its checkpoint and the context's head, whether its criteria select them
/// or not; 0 once it has caught up.
///
/// | Label | Description |
/// | --- | --- |
/// | `context` | The context the processor reads. |
/// | `processor` | The processor's name. |
pub const PROCESSOR_LAG_EVENTS: &str = "lamport_processor_lag_events";

/// Gauge: how many events a processor has parked, failed or waiting, counted every 15 seconds.
///
/// Queue workers count it in a tick on `PostgreSQL`, for every registered processor; 0 once
/// nothing is parked. With parking, a failing event no longer holds a processor's checkpoint, so
/// this gauge, not the lag, shows it.
///
/// | Label | Description |
/// | --- | --- |
/// | `context` | The context the processor reads. |
/// | `processor` | The processor's name. |
pub const PROCESSOR_PARKED_EVENTS: &str = "lamport_processor_parked_events";

/// Gauge: how many durable commands wait in a context's inbox, counted every 15 seconds.
///
/// Pending commands, whether they can run now or wait out a failed attempt's backoff. Queue
/// workers count it in a tick on `PostgreSQL`, and `lamport:work` counts the contexts it works.
///
/// | Label | Description |
/// | --- | --- |
/// | `context` | The context whose inbox is counted. |
pub const INBOX_DEPTH: &str = "lamport_inbox_depth";
