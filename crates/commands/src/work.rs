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
use lamport_store::{Store, trace};
use tracing::{Instrument as _, Span};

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
/// with, and the attempt has a span of its own, named after the command, in the trace it was
/// submitted in. The span fails with any failure but a rejection, as an HTTP request's fails with
/// a `5xx` and not with a `422`, and never says more of the error than its kind. The claim isn't
/// traced, so an idle worker exports nothing. Call it inside an application's context.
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
    let Some(claimed) = store.claim(context, policy.lease).instrument(trace::untraced()).await? else {
        return Ok(None);
    };
    #[cfg(feature = "failure_injection")]
    fail::fail_point!(lamport_core::failpoints::AFTER_CLAIM);
    let span = span(context, &claimed);
    trace::continue_from(&span, claimed.trace.as_ref());
    async {
        let worked = attempt(store, commands, context, policy, claimed).await;
        let failure = match &worked {
            Ok(Worked { outcome, .. }) => failure(outcome),
            Err(error) => Some(kind(error)),
        };
        if let Some(failure) = failure {
            Span::current()
                .record("otel.status_code", "error")
                .record("error.type", failure);
        }
        worked.map(Some)
    }
    .instrument(span)
    .await
}

/// Returns the span of the attempt `claimed`, with the attributes Laravel gives the span of a
/// queued job's attempt.
fn span(context: &ContextName, claimed: &Claimed) -> Span {
    tracing::info_span!(
        "lamport.attempt",
        attempt = claimed.attempts,
        otel.name = %claimed.name,
        otel.kind = "consumer",
        otel.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
        sentry.name = %claimed.name,
        sentry.op = "queue.process",
        messaging.system = "lamport",
        messaging.operation.name = "process",
        messaging.operation.type = "process",
        messaging.destination.name = %context,
        messaging.message.id = %claimed.id,
    )
}

/// Returns what failed an attempt, or `None` if it succeeded or the command was rejected.
///
/// It names the error's kind only: its message can quote the command's payload.
fn failure(outcome: &Attempted<Executed, CommandError<String>>) -> Option<&'static str> {
    match outcome {
        Attempted::Done(_) | Attempted::Failed(CommandError::Rejected(_)) => None,
        Attempted::LeaseLost => Some("lease_lost"),
        Attempted::Erased(_) => Some("invalid"),
        Attempted::Failed(CommandError::Conflict { .. }) => Some("conflict"),
        Attempted::Failed(CommandError::Invalid(error) | CommandError::Failed(error)) => Some(kind(error)),
    }
}

/// Returns the kind of `error`, as OpenTelemetry's `error.type`.
fn kind(error: &Error) -> &'static str {
    match error {
        Error::ConditionFailed => "conflict",
        Error::Invalid(_) => "invalid",
        Error::Internal(_) => "internal",
        Error::Storage(_) => "storage",
        Error::Unsupported(_) => "unsupported",
        // What OpenTelemetry names an error without a name of its own.
        _ => "_OTHER",
    }
}

/// Runs the claimed command `claimed`, and records how the attempt leaves it.
///
/// # Errors
///
/// Returns the errors of [`work`], but for those of the claim.
async fn attempt(
    store: &Store,
    commands: &Commands,
    context: &ContextName,
    policy: &Policy,
    claimed: Claimed,
) -> Result<Worked> {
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
    let outcome = if let Some(subject) = claimed.payload.erased().first() {
        Attempted::Erased(subject.clone())
    } else if claimed.attempts > policy.max_attempts {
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
    // A command whose subject was erased can't run as it was submitted, now or on another attempt.
    let (outcome, erased) = match outcome {
        Attempted::Erased(subject) => {
            let when = if claimed.payload.erased().is_empty() {
                "while"
            } else {
                "before"
            };
            let reason = format!("the personal data of its subject `{subject}` was erased {when} it ran");
            let failed = CommandError::Failed(Error::Invalid(reason.clone()));
            (Attempted::Failed(failed), Some(reason))
        }
        outcome => (outcome, None),
    };
    let settled = match &outcome {
        Attempted::Done(_) => Some(CommandStatus::Done),
        Attempted::LeaseLost | Attempted::Erased(_) => None,
        Attempted::Failed(error) => {
            let failure = match erased {
                Some(reason) => Failure::Dead(reason),
                None => policy.failure(&claimed, error),
            };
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
    Ok(Worked {
        id: claimed.id,
        name: claimed.name,
        attempts: claimed.attempts,
        outcome,
        settled,
    })
}
