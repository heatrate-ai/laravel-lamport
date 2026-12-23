//! Durable commands: submitting them to a context's inbox, once per idempotency key, and
//! claiming and running them, and what a failed attempt leaves.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod claim;
mod command_payloads;
mod console;
mod crashes;
mod erase;
mod failures;
mod fake_inbox;
mod inbox_depth;
mod memory_inbox;
mod personal_commands;
mod personal_crashes;
mod prune_commands;
mod submit;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
mod work;
mod work_wakes;
