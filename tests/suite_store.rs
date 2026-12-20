//! The event store: reads, appends, and the contract every engine keeps.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]

mod support;

mod concurrency;
mod contract;
mod criteria;
mod events;
mod metrics;
mod model;
mod names;
mod payloads;
mod receipts;
mod recorded_at;
mod store;
mod tables;
