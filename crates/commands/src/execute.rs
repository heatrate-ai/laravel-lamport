//! The executor: read, fold, decide, and append on condition, again while the condition fails.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::error::Error as StdError;
use std::fmt;

use lamport_core::{
    Append, AppendId, Appended, Condition, ContextName, Decider, Error, Metadata, NewEvent, Position, Selection,
};
use lamport_store::Store;
use laravel::http::StatusCode;

/// What running a command did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Executed {
    /// The positions of the events appended; `first` equals `next` when the command decided
    /// nothing.
    pub appended: Appended,
    /// Whether the run was answered from the receipt of an earlier run under the same
    /// idempotency key, without deciding or appending.
    pub deduplicated: bool,
}

/// Why a command did not run: it refused, it kept conflicting, or the store failed.
///
/// `?` in a handler turns it into a [`laravel::Error`] with an HTTP status: `422` for a
/// rejection, with the rejection as the message, or for invalid input, with what broke the
/// rule; `409` for a conflict; and for a failure, the store's [`Error`] as it is, a `500` unless
/// the application maps it.
///
/// It is not a [`std::error::Error`], as [`laravel::Error`] is not: Laravel's conversion from
/// any standard error would then take the place of the one that sets the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError<R> {
    /// The command refused, with its reason.
    Rejected(R),
    /// The command's condition failed on every run: events its criteria select kept being
    /// appended between its read and its append.
    Conflict {
        /// How many times the command ran.
        attempts: u32,
    },
    /// The command's criteria, its events, or its idempotency key broke a rule, as input from a
    /// client may: a tag value with a control character, an empty key, or an event over the
    /// store's [limits](lamport_core::Limits).
    Invalid(Error),
    /// The store failed, a stored event did not decode, or the run was set up wrongly: an
    /// undeclared context, or no application context.
    Failed(Error),
}

impl<R: fmt::Display> fmt::Display for CommandError<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(rejection) => rejection.fmt(f),
            Self::Conflict { attempts } => write!(
                f,
                "the command conflicted with concurrent appends on each of its {attempts} runs"
            ),
            Self::Invalid(error) | Self::Failed(error) => error.fmt(f),
        }
    }
}

impl<R> From<Error> for CommandError<R> {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// Turns a command's error into a Laravel error with an HTTP status, so handlers use `?`.
impl<R> From<CommandError<R>> for laravel::Error
where
    R: fmt::Display + fmt::Debug + Send + Sync + 'static,
{
    fn from(error: CommandError<R>) -> Self {
        match error {
            CommandError::Failed(error) => Self::from(error),
            refused @ (CommandError::Rejected(_) | CommandError::Invalid(_)) => {
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, Refused(refused))
            }
            conflict @ CommandError::Conflict { .. } => Self::new(StatusCode::CONFLICT, Refused(conflict)),
        }
    }
}

/// A rejection or a conflict as a standard error, which [`laravel::Error`] carries.
#[derive(Debug)]
struct Refused<R>(CommandError<R>);

impl<R: fmt::Display> fmt::Display for Refused<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<R: fmt::Display + fmt::Debug> StdError for Refused<R> {}

/// Runs `command` against `context` of `store`, again up to `retries` times while its condition
/// fails.
///
/// Each run reads the events the command's criteria select, folds them with
/// [`Decider::evolve`], asks [`Decider::decide`], and appends the events decided on condition
/// that nothing the criteria select was appended since the read. A command deciding nothing
/// appends nothing, unless it runs under a key, whose receipt is then kept.
///
/// The events are stored with `metadata`, and with the trace of this run in place of its own.
///
/// Under `key`, a run whose actor, as `metadata` has them, already has a receipt for the key is
/// answered with its positions, without deciding: the key names one request of that actor, which
/// runs once.
///
/// # Errors
///
/// Returns [`CommandError::Rejected`] if the command refuses, [`CommandError::Conflict`] if its
/// condition fails on every run, [`CommandError::Invalid`] if the command's criteria or events
/// break a rule for names, or an event is over the store's limits, and
/// [`CommandError::Failed`] if the store fails or a stored event does not decode.
#[tracing::instrument(name = "lamport.execute", skip_all, fields(command = C::NAME, context = %context))]
pub async fn execute<C>(
    store: &Store,
    context: &ContextName,
    retries: u32,
    command: &C,
    metadata: &Metadata,
    key: Option<&AppendId>,
) -> Result<Executed, CommandError<C::Rejection>>
where
    C: Decider + Sync,
{
    let actor = metadata.actor.as_ref();
    if let Some(key) = key
        && let Some(appended) = store.receipt(context, actor, key).await?
    {
        return Ok(Executed {
            appended,
            deduplicated: true,
        });
    }
    let metadata = Metadata {
        trace: lamport_store::trace::current().map(|trace| trace.parent),
        ..metadata.clone()
    };
    let attempts = retries.saturating_add(1);
    // ponytail: runs again at once, without backoff; add jittered backoff if contended
    // commands ever waste their runs.
    for attempt in 1..=attempts {
        let criteria = command.criteria().map_err(CommandError::Invalid)?;
        let Selection { head, events } = store.read(context, &criteria, Position::ZERO, None).await?;
        let decided = decide(command, &events)?;
        if decided.is_empty() && key.is_none() {
            return Ok(Executed {
                appended: Appended {
                    first: head,
                    next: head,
                },
                deduplicated: false,
            });
        }
        let append = Append {
            events: decided,
            condition: Some(Condition { marker: head, criteria }),
            metadata: metadata.clone(),
            id: key.cloned(),
        };
        // ponytail: a run racing another under the same key that decided the same events gets
        // the first run's positions with `deduplicated` false; report repeats from the store if
        // that ever matters.
        match store.append(context, &append).await {
            Ok(appended) => {
                #[cfg(feature = "failure_injection")]
                fail::fail_point!(lamport_core::failpoints::AFTER_APPEND);
                return Ok(Executed {
                    appended,
                    deduplicated: false,
                });
            }
            Err(Error::ConditionFailed) => {
                tracing::debug!(attempt, "the condition failed; running the command again");
            }
            // With a receipt by now, a run of the same request appended other events under the
            // key since the check above: the key names one request, so its run answers this one.
            // Without one, an event is over the store's limits: the read above found the context,
            // and its head is the marker.
            Err(error @ Error::Invalid(_)) => {
                let earlier = match key {
                    Some(key) => store.receipt(context, actor, key).await?,
                    None => None,
                };
                return match earlier {
                    Some(appended) => Ok(Executed {
                        appended,
                        deduplicated: true,
                    }),
                    None => Err(CommandError::Invalid(error)),
                };
            }
            Err(error) => return Err(CommandError::Failed(error)),
        }
    }
    Err(CommandError::Conflict { attempts })
}

/// Folds `events` into the command's state and returns the events it decides.
///
/// # Errors
///
/// Returns the command's rejection, or the error of an event it cannot decode or decided
/// events that break a rule.
fn decide<C: Decider>(
    command: &C,
    events: &[lamport_core::StoredEvent],
) -> Result<Vec<NewEvent>, CommandError<C::Rejection>> {
    let state = events
        .iter()
        .try_fold(C::State::default(), |state, event| command.evolve(state, event))?;
    let decided = command.decide(&state).map_err(CommandError::Rejected)?;
    decided.into_new_events().map_err(CommandError::Invalid)
}
