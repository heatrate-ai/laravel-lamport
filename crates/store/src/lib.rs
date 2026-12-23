//! The event store: one handle over the engine an application configures.
//!
//! Applications use it through the `laravel-lamport` package, which re-exports [`Store`] and, with the
//! `database-postgres` feature, the context tables.
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

#[cfg(feature = "database-postgres")]
mod postgres;
mod store;
pub mod trace;

#[cfg(feature = "database-postgres")]
pub use postgres::{
    Channel, ContextTables, Listener, Notification, TableName, check_listen_url, create_context_tables,
    create_personal_statements, create_personal_tables, create_statements, drop_context_tables, drop_personal_tables,
};
pub use store::Store;
