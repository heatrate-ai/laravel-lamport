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
//! | `database-postgres` | The `PostgreSQL` engine, and [`migration!`] for a context's tables |
//! | `personal-tags` | `Tag::personal` and `#[tag(personal, subject = "...")]`, for criteria on personal data, such as an email registered once |
//! | `opentelemetry` | The OpenTelemetry trace each event records, and the traces durable commands continue |
//! | `testing` | Test helpers for applications, in [`testing`]. Enable it in `[dev-dependencies]` only |
//! | `failure_injection` | Failpoints in the durable worker, for Lamport's own crash tests. Not for applications |

// docs.rs documents on nightly with `--cfg docsrs`: each item's page then says which feature it needs.
#![cfg_attr(docsrs, feature(doc_cfg))]

mod actor;
pub mod config;
mod console;
mod erase;
mod execute;
mod foundation;
pub mod http;
mod process;
mod submit;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(feature = "database-postgres")]
mod wake;
mod work;

#[doc(inline)]
pub use actor::actor;
#[doc(inline)]
pub use erase::erase;
pub use execute::{Execution, execute};
#[doc(inline)]
pub use foundation::{LamportServiceProvider, prune_commands, prune_personal, prune_receipts, prune_snapshots};
#[doc(inline)]
pub use lamport_commands::{CommandError, Commands, Executed, RegistersCommands, SubmitError, Worked};
#[doc(inline)]
pub use lamport_processors::{
    Processed, Processor, ProcessorState, Processors, Progress, RegistersProcessors, Replayed,
};
pub use process::{parked, process, processors, replay, retry_parked};
pub use submit::{Submission, submit};
pub use work::{Work, work};

#[doc(hidden)]
pub use lamport_core::__private;
#[doc(hidden)]
pub use lamport_core::failpoints;
pub use lamport_core::metrics;
#[doc(inline)]
pub use lamport_core::{
    Actor, Append, AppendId, Appended, Attempted, Batch, Causation, Claimed, Command, CommandId, CommandName,
    CommandStatus, Condition, ContextName, CorrelationId, Criterion, DeadLetter, Decider, Error, Event, EventName,
    Events, Failure, FromSnapshot, Limits, Metadata, NewCommand, NewEvent, NewSnapshot, Parked, ParkedFailure, Payload,
    Personal, PersonalDataErased, PersonalEntry, PersonalField, PersonalTag, Position, ProcessorName, ProcessorStatus,
    Result, Selection, SnapshotKey, Snapshots, StoredEvent, StoredSnapshot, Submitted, Tag, TagKey, TagValue,
    TraceContext, TraceParent,
};
#[doc(inline)]
pub use lamport_macros::{Command, Event, command, event};
#[doc(inline)]
pub use lamport_store::Store;
#[cfg(feature = "database-postgres")]
#[doc(inline)]
pub use lamport_store::{
    ContextTables, TableName, create_context_tables, create_personal_tables, drop_context_tables, drop_personal_tables,
};

/// Defines the migration that creates a context's tables, as Lamport's config names them.
///
/// Put it alone in a migration file of your application. Without an argument it creates the
/// tables of the configured default context; with a context's name, that declared context's
/// tables. The names come from the [`config::Lamport`] section, `lamport_events` and so on by
/// default. The tables are created on the migration's connection, the default one. The migration
/// fails for a context the config does not declare, and for one configured on another
/// connection, whose tables [`create_context_tables`] creates on that connection. A context
/// whose personal data has a connection of its own (`LAMPORT_PERSONAL_CONNECTION`) gets its
/// other tables here; [`create_personal_tables`] creates the personal data's on that connection.
///
/// Because the migration follows the config, a test application whose config names other
/// tables must not use `refresh_database`: it would build a shared test database with those
/// tables in place of the usual ones, and other tests borrowing it would miss theirs.
///
/// # Examples
///
/// ```ignore
/// // database/migrations/2026_12_12_000000_create_lamport_tables.rs
/// lamport::migration!();
/// ```
///
/// ```ignore
/// // database/migrations/2026_12_12_000001_create_billing_tables.rs
/// lamport::migration!("billing");
/// ```
#[cfg(feature = "database-postgres")]
#[macro_export]
macro_rules! migration {
    () => {
        /// Creates the default context's tables, as Lamport's config names them.
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::create_context_tables(tx, &$crate::__migration_tables(::core::option::Option::None)?).await
        }
    };
    ($context:literal) => {
        /// Creates the context's tables, as Lamport's config names them.
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            $crate::create_context_tables(
                tx,
                &$crate::__migration_tables(::core::option::Option::Some($context))?,
            )
            .await
        }
    };
}

/// Returns the tables [`migration!`] creates for `context`, or for the default context.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the context's name or a table name breaks its rule.
#[cfg(feature = "database-postgres")]
#[doc(hidden)]
pub fn __migration_tables(context: Option<&str>) -> Result<ContextTables> {
    foundation::migration_tables(context)
}

/// Returns the statements that create `tables`, then those that create its tables of personal
/// data when they are on a connection of their own: what the test of the tables' file reads.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if two of the tables have the same name.
#[cfg(feature = "database-postgres")]
#[doc(hidden)]
pub fn __create_statements(tables: &ContextTables) -> Result<(Vec<String>, Vec<String>)> {
    let apart = tables.personal_connection.is_some() && tables.personal_connection != tables.connection;
    let personal = if apart {
        lamport_store::create_personal_statements(tables)
    } else {
        Vec::new()
    };
    Ok((lamport_store::create_statements(tables)?, personal))
}

/// Compiles the README's example with the doctests, so it keeps up with the API.
#[doc = include_str!("../README.md")]
#[cfg(doctest)]
pub struct ReadmeDoctests;
