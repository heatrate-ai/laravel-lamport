//! Durable commands: submitting them to a context's inbox, once per idempotency key, and
//! claiming them to run.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod claim;
mod submit;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
