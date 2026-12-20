//! OpenTelemetry: the traces Laravel exports of commands, and the trace their events record.
//!
//! Each test installs the process's logger, so each needs a process of its own, as nextest gives it.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

#[allow(dead_code, reason = "each suite uses some of the shared commands")]
mod courses;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
mod traces;
