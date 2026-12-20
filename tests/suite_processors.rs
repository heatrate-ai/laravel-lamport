//! Event processors: registering them, what boot refuses, running them, replaying them, and workers that stop mid-batch.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "tests and their helpers panic on failure by design"
)]
#![allow(
    clippy::unused_async_trait_impl,
    reason = "test processors that change nothing keep the `async fn` an application writes"
)]

mod memory_processors;
mod parked;
mod parking;
mod process;
mod processor_crashes;
mod processor_registry;
mod replay;
mod status;
#[allow(dead_code, reason = "each suite uses some of the shared helpers")]
mod support;
mod wake;
