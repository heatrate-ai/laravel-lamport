//! The names of the failpoints in the durable worker, for Lamport's own crash tests.
//!
//! The names are always compiled; the points fire only in a build with the
//! `failure_injection` feature, configured with the `fail` crate, such as
//! `fail::cfg(BEFORE_DONE, "1*panic")`. A panic at a point stands in for a worker that stops
//! there: its transaction rolls back and its lease stays until it runs out.

/// Fires in the worker right after it claims a command, before it runs it.
pub const AFTER_CLAIM: &str = "lamport::after-claim";

/// Fires in the executor right after its append succeeds, inside a worker's transaction for a
/// durable command.
pub const AFTER_APPEND: &str = "lamport::after-append";

/// Fires in a worker's transaction after the command ran, right before it is marked done.
pub const BEFORE_DONE: &str = "lamport::before-done";
