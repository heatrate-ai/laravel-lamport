//! The event store: reads, appends, and the contract every engine keeps.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;

mod concurrency;
mod contract;
mod criteria;
mod erase_races;
mod events;
mod metrics;
mod model;
mod names;
mod notify;
mod payloads;
mod personal_apart;
mod personal_data;
mod personal_tags;
mod receipts;
mod recorded_at;
mod snapshots;
mod store;
mod tables;
