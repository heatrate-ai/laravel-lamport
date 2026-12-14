//! `lamport::work`: claims one durable command from the application's inbox and runs it.

use std::pin::Pin;

use lamport_commands::{Commands, Worked};
use lamport_core::Error;

use crate::execute::{Running, running};

/// Claims the oldest available durable command of the default context and runs it, when awaited.
///
/// The command is held for `LAMPORT_COMMAND_LEASE` and runs by its registered name, from its
/// payload, under its idempotency key, with up to `LAMPORT_CONFLICT_RETRIES` reruns on conflict.
/// Its events and its completion commit in one transaction: if its lease ran out and another
/// worker claimed it again meanwhile, this attempt rolls back and that one stands. Returns
/// `None` when no command is available. Name another context with [`context`](Work::context).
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
            lamport_commands::work(
                &store,
                &commands,
                &context,
                config.conflict_retries,
                config.command_lease,
            )
            .await
        })
    }
}
