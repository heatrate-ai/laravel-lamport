//! `lamport::work`: claims one durable command from the application's inbox and runs it.

use std::pin::Pin;

use lamport_commands::{Commands, Policy, Worked};
use lamport_core::Error;

use crate::execute::{Running, running};

/// Claims the oldest available durable command of the default context and runs it, when awaited.
///
/// The command is held for `LAMPORT_COMMAND_LEASE` and runs by its registered name, from its
/// payload, with up to `LAMPORT_CONFLICT_RETRIES` reruns on conflict.
/// Its events and its completion commit in one transaction: if its lease ran out and another
/// worker claimed it again meanwhile, this attempt rolls back and that one stands. A rejection
/// marks the command rejected. Any other failure runs it again after `LAMPORT_COMMAND_BACKOFF`,
/// doubled for each attempt, until its `LAMPORT_COMMAND_MAX_ATTEMPTS`th, whose failure makes it
/// dead, with a dead letter. Returns `None` when no command is available. Name another context
/// with [`context`](Work::context).
///
/// The attempt has the actor, the request id, and the logged context values the command was
/// submitted with, in place of the worker's own, which are back once it ends. Its events record
/// the command's id in the inbox as their [`causation`](crate::Metadata::causation).
///
/// # Examples
///
/// ```ignore
/// while let Some(worked) = lamport::work().await? {
///     tracing::info!(command = %worked.id, "worked a durable command");
/// }
/// ```
pub fn work() -> Work {
    Work { context: None }
}

/// A worker's turn at the inbox: [`work`] returns it, and awaiting it claims and runs a command.
#[derive(Debug)]
#[must_use = "a command is worked only when awaited"]
pub struct Work {
    context: Option<String>,
}

impl Work {
    /// Works the inbox of the declared context `context`, not the default one. An undeclared
    /// context fails the turn.
    pub fn context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }
}

impl IntoFuture for Work {
    type Output = Result<Option<Worked>, Error>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Running { config, context, store } = running(self.context).await?;
            let commands = laravel::container::resolve::<Commands>()
                .await
                .map_err(|error| Error::Internal(format!("the command registry: {error}")))?;
            let policy = Policy {
                lease: config.command_lease,
                conflict_retries: config.conflict_retries,
                max_attempts: config.command_max_attempts,
                backoff: config.command_backoff,
            };
            lamport_commands::work(&store, &commands, &context, &policy).await
        })
    }
}
