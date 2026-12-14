//! Working the inbox: claiming a durable command and running it in one transaction.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::time::Duration;

use lamport_core::{Attempted, CommandId, ContextName, Error, Result};
use lamport_store::Store;

use crate::{CommandError, Commands, Executed};

/// One durable command a worker claimed and attempted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worked {
    /// The inbox's identifier for the command.
    pub id: CommandId,
    /// The attempt this was, counting from 1.
    pub attempts: u32,
    /// How the attempt ended, a rejection as its text.
    pub outcome: Attempted<Executed, CommandError<String>>,
}

/// Claims the oldest available durable command of `context` under `lease`, and runs it.
///
/// The command runs by its registered name, from its payload, under its idempotency key, with up
/// to `retries` reruns on conflict, and is marked done in the transaction that appends its
/// events. Returns `None` when no command is available.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] on the memory store, which has no inbox, [`Error::Invalid`] for
/// a lease of zero, and [`Error::Storage`] if the database fails while claiming or completing.
/// How the command itself fared is the returned [`Worked::outcome`].
pub async fn work(
    store: &Store,
    commands: &Commands,
    context: &ContextName,
    retries: u32,
    lease: Duration,
) -> Result<Option<Worked>> {
    let Some(claimed) = store.claim(context, lease).await? else {
        return Ok(None);
    };
    let outcome = match commands.runner(claimed.name.as_str()) {
        None => Attempted::Failed(CommandError::Failed(Error::Invalid(format!(
            "no durable command named `{}` is registered",
            claimed.name
        )))),
        Some(run) => {
            store
                .complete(context, &claimed, async || {
                    run(store, context, retries, &claimed.payload, &claimed.key).await
                })
                .await?
        }
    };
    Ok(Some(Worked {
        id: claimed.id,
        attempts: claimed.attempts,
        outcome,
    }))
}
