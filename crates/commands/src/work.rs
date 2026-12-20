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

use lamport_core::{
    Attempted, Causation, Claimed, CommandId, CommandName, CommandStatus, ContextName, Error, Failure, Metadata, Result,
};
use lamport_store::Store;

use crate::carried::Carried;
use crate::{CommandError, Commands, Executed};

/// How a worker runs durable commands: their lease, their reruns on conflict, and their retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// How long a claim holds a command.
    pub lease: Duration,
    /// How many more times an attempt reruns the command when its condition fails.
    pub conflict_retries: u32,
    /// How many attempts a command gets; a failure on the last makes it dead.
    pub max_attempts: u32,
    /// How long a command waits after its first failed attempt; each later failure doubles it.
    pub backoff: Duration,
}

impl Policy {
    /// Returns how the failed attempt at `claimed` leaves it: rejected for a rejection, dead at
    /// the last attempt, and otherwise retried after the backoff for that attempt.
    fn failure(&self, claimed: &Claimed, error: &CommandError<String>) -> Failure {
        match error {
            CommandError::Rejected(reason) => Failure::Rejected(reason.clone()),
            error if claimed.attempts >= self.max_attempts => Failure::Dead(error.to_string()),
            error => {
                let doublings = claimed.attempts.saturating_sub(1).min(31);
                Failure::Retry {
                    error: error.to_string(),
                    delay: self.backoff.saturating_mul(1_u32 << doublings),
                }
            }
        }
    }
}

/// One durable command a worker claimed and attempted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worked {
    /// The inbox's identifier for the command.
    pub id: CommandId,
    /// The command's name, which it ran by.
    pub name: CommandName,
    /// The attempt this was, counting from 1.
    pub attempts: u32,
    /// How the attempt ended, a rejection as its text.
    pub outcome: Attempted<Executed, CommandError<String>>,
    /// Where the attempt left the command: `Done`, `Rejected`, `Pending` to run again after its
    /// backoff, or `Dead`. `None` when its lease ran out and another worker claimed it again, so
    /// that worker's attempt decides.
    pub settled: Option<CommandStatus>,
}

/// Claims the oldest available durable command of `context` and runs it, as `policy` says.
///
/// The command runs by its registered name, from its payload, and is marked done in the
/// transaction that appends its events, so it runs once. A rejection marks it rejected; any
/// other failure retries it after a backoff that doubles with each attempt, until its last
/// attempt, whose failure makes it dead, with a dead letter. A command claimed past its last
/// attempt, because a worker stopped mid-attempt and its lease ran out, is made dead without
/// running. Returns `None` when no command is available.
///
/// Until the attempt is recorded, the current context has the values the command was submitted
/// with. Call it inside an application's context.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a lease of zero or a backoff too long for Laravel's clock, and [`Error::Storage`] if the
/// database fails while claiming or recording the attempt. How the command itself fared is the
/// returned [`Worked::outcome`].
pub async fn work(
    store: &Store,
    commands: &Commands,
    context: &ContextName,
    policy: &Policy,
) -> Result<Option<Worked>> {
    let Some(claimed) = store.claim(context, policy.lease).await? else {
        return Ok(None);
    };
    #[cfg(feature = "failure_injection")]
    fail::fail_point!(lamport_core::failpoints::AFTER_CLAIM);
    let _carried = Carried::from(&claimed);
    let metadata = Metadata {
        actor: claimed.actor.clone(),
        correlation: claimed.correlation.clone(),
        causation: Some(Causation {
            command: claimed.name.clone(),
            id: Some(claimed.id),
        }),
        trace: None,
    };
    let outcome = if claimed.attempts > policy.max_attempts {
        Attempted::Failed(CommandError::Failed(Error::Internal(format!(
            "the command used its {} attempts: the last ended with its lease, before it finished",
            policy.max_attempts
        ))))
    } else {
        match commands.runner(claimed.name.as_str()) {
            None => Attempted::Failed(CommandError::Failed(Error::Invalid(format!(
                "no durable command named `{}` is registered",
                claimed.name
            )))),
            Some(run) => {
                store
                    .complete(context, &claimed, async || {
                        run(store, context, policy.conflict_retries, &claimed.payload, &metadata).await
                    })
                    .await?
            }
        }
    };
    let settled = match &outcome {
        Attempted::Done(_) => Some(CommandStatus::Done),
        Attempted::LeaseLost => None,
        Attempted::Failed(error) => {
            let failure = policy.failure(&claimed, error);
            let status = match failure {
                Failure::Rejected(_) => CommandStatus::Rejected,
                Failure::Retry { .. } => CommandStatus::Pending,
                Failure::Dead(_) => CommandStatus::Dead,
            };
            store.fail(context, &claimed, &failure).await?.then_some(status)
        }
    };
    tracing::info!(
        context = %context,
        command = %claimed.id,
        name = %claimed.name,
        attempts = claimed.attempts,
        settled = ?settled,
        "worked a durable command"
    );
    Ok(Some(Worked {
        id: claimed.id,
        name: claimed.name,
        attempts: claimed.attempts,
        outcome,
        settled,
    }))
}
