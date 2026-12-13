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
#[cfg(feature = "database-postgres")]
#[doc(inline)]
pub use lamport_store::{ContextTables, TableName, create_context_tables};

/// Defines the migration that creates a context's tables, under their default names.
///
/// Put it alone in a migration file of your application. Without an argument it creates the
/// tables of the default context ([`ContextName::default`]), `lamport_events` and so on; with a
/// context's name, that context's tables. To rename a table, write the migration with [`create_context_tables`]
/// instead.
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
        /// Creates the default context's tables under their default names.
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            let context = <$crate::ContextName as ::core::default::Default>::default();
            $crate::create_context_tables(tx, &$crate::ContextTables::new(&context)?).await
        }
    };
    ($context:literal) => {
        /// Creates the context's tables under their default names.
        pub async fn migrate(tx: &mut ::laravel::db::Transaction<'_>) -> ::laravel::Result<()> {
            let context = $crate::ContextName::new($context)?;
            $crate::create_context_tables(tx, &$crate::ContextTables::new(&context)?).await
        }
    };
}
