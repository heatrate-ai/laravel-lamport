//! Commands: deciding on the events their criteria select, and the helpers that test them.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod courses;
mod execute;
mod registry;
mod scenario;
