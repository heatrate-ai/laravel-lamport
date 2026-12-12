//! The event store: one handle over the engine an application configures.
//!
//! Applications use it through the `laravel-lamport` package, which re-exports [`Store`].
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

mod store;

pub use store::Store;
