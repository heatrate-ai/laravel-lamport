//! The workbench over HTTP: what an application's users reach through Lamport.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod http_courses;
mod http_health;
mod http_identity;
mod http_personal_data;
mod http_roster;
mod http_snapshots;
mod http_traces;
mod http_waking;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
#[path = "../workbench/app/mod.rs"]
mod workbench;
mod workbench_load;
mod workbench_race;
mod workbench_start;
