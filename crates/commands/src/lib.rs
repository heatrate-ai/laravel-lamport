//! Running commands: read what a command's criteria select, decide, and append on condition.
//!
//! Applications use it through the `laravel-lamport` package, which re-exports what is public
//! here and runs commands with `lamport::execute`.
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

mod backoff;
mod carried;
mod execute;
mod registry;
mod submit;
mod work;

pub use carried::{ACTOR, CORRELATION, RECORDED, REQUEST};
pub use execute::{CommandError, Executed, execute};
pub use registry::{Commands, RegistersCommands};
pub use submit::SubmitError;
pub use work::{Policy, Worked, work};
