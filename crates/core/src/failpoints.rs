//! The names of the failpoints in the durable worker and the processor runner, for Lamport's
//! own crash tests.
//!
//! The names are always compiled; the points fire only in a build with the
//! `failure_injection` feature, configured with the `fail` crate, such as
//! `fail::cfg(BEFORE_DONE, "1*panic")`. A panic at a point stands in for a worker that stops
//! there: its transaction rolls back, and a command's lease stays until it runs out.

/// Fires in the worker right after it claims a command, before it runs it.
pub const AFTER_CLAIM: &str = "lamport::after-claim";

/// Fires in the executor right after its append succeeds, inside a worker's transaction for a
/// durable command.
pub const AFTER_APPEND: &str = "lamport::after-append";

/// Fires in an append whose personal data is kept on another connection, right after that data
/// was written there and before the events' transaction begins.
pub const AFTER_PERSONAL_WRITE: &str = "lamport::after-personal-write";

/// Fires in a worker's transaction after the command ran, right before it is marked done.
pub const BEFORE_DONE: &str = "lamport::before-done";

/// Fires in a processor's batch after it applied its events, right before its checkpoint moves,
/// inside the batch's transaction.
pub const BEFORE_CHECKPOINT: &str = "lamport::before-checkpoint";
