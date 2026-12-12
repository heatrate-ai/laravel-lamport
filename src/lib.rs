//! # Lamport for Laravel
//!
//! Event sourcing with dynamic consistency boundaries for Laravel for Rust.
//!
//! Lamport stores tagged events with gap-free positions. Commands read the events their criteria
//! select, decide what happens next, and append new events only if nothing matching those
//! criteria was appended in the meantime. Durable commands run from an inbox in the database, and
//! event processors keep read models up to date with checkpoints.
//!
//! The store runs in memory or on `PostgreSQL`, chosen by configuration.
//!
//! # Features
//!
//! | Feature | Enables |
//! | --- | --- |
//! | `testing` | Test helpers for applications, in [`testing`]. Enable it in `[dev-dependencies]` only |

#[cfg(feature = "testing")]
pub mod testing;

#[doc(inline)]
pub use lamport_core::{
    Append, AppendId, Appended, Command, Condition, ContextName, Criterion, Error, Event, EventName, Events, NewEvent,
    Payload, Position, Result, Selection, StoredEvent, Tag, TagKey, TagValue,
};
#[doc(inline)]
pub use lamport_macros::Event;
#[doc(inline)]
pub use lamport_store::Store;
