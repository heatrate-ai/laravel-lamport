//! The workbench over HTTP: what an application's users reach through Lamport.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod http_health;
#[path = "../workbench/app/mod.rs"]
mod workbench;
