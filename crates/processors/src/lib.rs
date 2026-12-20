//! Event processors: read models kept up to date from a context's events, with checkpoints.
//!
//! Applications use it through the `laravel-lamport` package, which re-exports what is public
//! here.
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

mod parked;
mod processor;
mod registry;
mod run;
mod status;

pub use parked::{ParkedEvents, measure, parked, retry_parked};
pub use processor::Processor;
pub use registry::{Processors, RegistersProcessors};
pub use run::{Processed, Progress, Replayed, catch_up, process, process_reading, replay};
pub use status::{ProcessorState, processors};
