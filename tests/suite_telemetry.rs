//! OpenTelemetry: the traces Laravel exports of commands, and the trace their events record.
//!
//! Each test installs the process's logger, so each needs a process of its own, as nextest gives it.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]
#![allow(
    clippy::unused_async_trait_impl,
    reason = "test processors that change nothing keep the `async fn` an application writes"
)]

#[allow(dead_code, reason = "each suite uses some of the shared commands")]
mod courses;
mod erase_spans;
mod idle;
mod snapshot_spans;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
mod traces;
