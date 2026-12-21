//! The core of Lamport for Laravel: errors, the event model, criteria, and the memory engine.
//!
//! This crate has no Laravel dependency. Applications use it through the `laravel-lamport`
//! package, which re-exports what they need.
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

mod checkpoint;
mod command;
mod criteria;
mod decide;
mod error;
mod event;
#[doc(hidden)]
pub mod failpoints;
mod fields;
mod inbox;
mod limits;
mod memory;
mod memory_inbox;
mod metadata;
pub mod metrics;
mod names;
mod park;
mod personal;
mod snapshot;

pub use checkpoint::{Batch, ProcessorStatus};
pub use command::{Decider, Events};
pub use criteria::{Condition, Criterion};
pub use decide::{Append, Decision, Earlier, decide};
pub use error::{Error, Result};
pub use event::{Appended, Event, NewEvent, Payload, StoredEvent};

/// What the derives of `lamport` expand to. Not part of the API.
#[doc(hidden)]
pub mod __private {
    pub use serde;

    pub use crate::fields::{Reader, Writer};
    pub use crate::personal::PersonalValue;
}
pub use inbox::{
    Attempted, Claimed, Command, CommandId, CommandStatus, DeadLetter, Failure, NewCommand, Submitted, SubmittedCommand,
};
pub use limits::Limits;
pub use memory::{MemoryEngine, Selection};
pub use metadata::{Causation, Metadata, TraceContext, TraceParent};
pub use names::{
    Actor, AppendId, CommandName, ContextName, CorrelationId, EventName, Position, ProcessorName, Tag, TagKey, TagValue,
};
pub use park::{Parked, ParkedFailure, Parking, Walk, Walked, check_tag, failures};
pub use personal::{Personal, PersonalDataErased, PersonalEntry, PersonalField, PersonalTag, merge};
pub use snapshot::{FromSnapshot, NewSnapshot, SnapshotKey, Snapshots, StoredSnapshot};
