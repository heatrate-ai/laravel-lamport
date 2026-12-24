//! Installing Lamport in an application: its config, its service provider, and its migrations.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;

mod config_section;
mod guides;
mod provider;
mod record;
mod release;
