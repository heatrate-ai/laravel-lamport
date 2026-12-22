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
    Append, AppendId, Appended, CommandName, Condition, ContextName, Criterion, Decider, Error, Events, FromSnapshot,
    Metadata, NewSnapshot, Position, Selection, SnapshotKey, Snapshots,
};
use lamport_store::Store;
use laravel::http::StatusCode;

use crate::backoff::Waits;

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
/// Before each of those runs it waits a random time, under a ceiling that starts at a few
/// milliseconds and doubles with each wait. All the waits of one call stay under a second.
///
/// Each run reads the events the command's criteria select, a thousand at a time, folds them
/// with [`Decider::evolve`], asks [`Decider::decide`], and appends the events decided on
/// condition that nothing the criteria select was appended since the first of those reads. A command deciding nothing
/// appends nothing, unless it runs under a key, whose receipt is then kept.
///
/// The events are stored with `metadata`, and with the trace of this run in place of its own.
///
/// A decider with [snapshots](Decider::snapshots) starts from its snapshot and folds only the
/// events after it. The span `lamport.execute` says how its last run started, as `snapshot`:
/// `none` for a decider without snapshots, `hit` from a snapshot, `miss` without one, or
/// `ignored` for one whose state no longer decodes; and how many events it folded, as `folded`.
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
#[tracing::instrument(name = "lamport.execute", skip_all, fields(
    command = C::NAME,
    context = %context,
    snapshot = tracing::field::Empty,
    folded = tracing::field::Empty,
))]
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
    let mut waits = Waits::default();
    for attempt in 1..=attempts {
        let criteria = command.criteria().map_err(CommandError::Invalid)?;
        let (head, decided, snapshot) = {
            let Folded { head, state, snapshot } = fold(store, context, command, &criteria).await?;
            (head, command.decide(&state), snapshot)
        };
        let ran = run(store, context, head, decided, criteria, &metadata, key).await;
        keep(store, context, snapshot).await;
        if let Some(executed) = ran? {
            return Ok(executed);
        }
        if attempt < attempts {
            // Runs made at once read the same events and lose to the same append.
            let wait = waits.next();
            tracing::debug!(
                attempt,
                ?wait,
                "the condition failed; running the command again after a wait"
            );
            laravel::task::sleep(wait).await;
        }
    }
    Err(CommandError::Conflict { attempts })
}

/// How many events a fold reads at a time: with the state, what a run holds in memory.
const PAGE: usize = 1_000;

/// What a run folded: the context's head when it read, the state, and the snapshot to keep of
/// it, if the decider has snapshots and the run folded enough events to write one.
struct Folded<S> {
    head: Position,
    state: S,
    snapshot: Option<NewSnapshot>,
}

/// Reads the events `criteria` select, a page at a time, and folds them into the command's
/// state.
///
/// The head is that of the first read. An event appended since is left for the append's
/// condition to find, so the state is that of the events before the head whatever is appended
/// while the fold reads on.
///
/// A decider with [snapshots](Decider::snapshots) starts from its snapshot, if there is one
/// that decodes, and folds only the events after it; one that doesn't decode is logged and
/// ignored, and every event is read again. A run that folds at least the decider's threshold of
/// events, or else the store's, returns a snapshot of its state to keep.
///
/// # Errors
///
/// Returns [`CommandError::Failed`] if the store fails or a stored event does not decode, and
/// [`CommandError::Invalid`] if the command's name breaks the rule for names.
async fn fold<C: Decider>(
    store: &Store,
    context: &ContextName,
    command: &C,
    criteria: &[Criterion],
) -> Result<Folded<C::State>, CommandError<C::Rejection>> {
    let snapshots = C::snapshots().map(|snapshots| {
        let key = snapshots.key(context, C::NAME, criteria);
        (snapshots, key)
    });
    let (start, first) = if let Some((snapshots, key)) = &snapshots {
        let read = store.read_from_snapshot(context, criteria, key, Some(PAGE)).await?;
        start::<C>(snapshots, read)
    } else {
        tracing::Span::current().record("snapshot", "none");
        (None, None)
    };
    let first = match first {
        Some(first) => first,
        None => store.read(context, criteria, Position::ZERO, Some(PAGE)).await?,
    };
    let Selection { head, mut events } = first;
    let mut state = start.unwrap_or_default();
    let mut folded = 0_u64;
    loop {
        let read = events.len();
        events.retain(|event| event.position < head);
        state = events
            .iter()
            .try_fold(state, |state, event| command.evolve(state, event))?;
        folded = folded.saturating_add(u64::try_from(events.len()).unwrap_or(u64::MAX));
        // A page that isn't full is the last one, and so is one that reached the head.
        let Some(last) = events.last().filter(|_| read >= PAGE && events.len() == read) else {
            break;
        };
        let next = Position::new(last.position.value().saturating_add(1));
        events = store.read(context, criteria, next, Some(PAGE)).await?.events;
    }
    tracing::Span::current().record("folded", folded);
    let snapshot = match snapshots {
        Some((snapshots, key)) => snapshot_of::<C>(store, snapshots, key, criteria, head, &state, folded)?,
        None => None,
    };
    Ok(Folded { head, state, snapshot })
}

/// Returns the state a fold starts from and the first page of its events, from what a read from
/// a snapshot found, and records on the run's span how the snapshot served.
///
/// A snapshot whose state no longer decodes is logged and ignored: there is then no state and
/// no page, so that every event is read again.
fn start<C: Decider>(snapshots: &Snapshots<C::State>, read: FromSnapshot) -> (Option<C::State>, Option<Selection>) {
    let FromSnapshot { snapshot, selection } = read;
    let span = tracing::Span::current();
    match snapshot.map(|kept| snapshots.decode(&kept.state)) {
        Some(Ok(state)) => {
            span.record("snapshot", "hit");
            (Some(state), Some(selection))
        }
        Some(Err(error)) => {
            span.record("snapshot", "ignored");
            tracing::warn!(command = C::NAME, %error, "ignored the command's snapshot");
            (None, None)
        }
        None => {
            span.record("snapshot", "miss");
            (None, Some(selection))
        }
    }
}

/// Returns the snapshot to keep of `state`, read at `head`, if the run `folded` at least the
/// decider's threshold of events, or else the store's.
///
/// A state that doesn't encode is logged, and no snapshot is kept of it.
///
/// # Errors
///
/// Returns [`CommandError::Invalid`] if the command's name breaks the rule for names.
fn snapshot_of<C: Decider>(
    store: &Store,
    snapshots: Snapshots<C::State>,
    key: SnapshotKey,
    criteria: &[Criterion],
    head: Position,
    state: &C::State,
    folded: u64,
) -> Result<Option<NewSnapshot>, CommandError<C::Rejection>> {
    let threshold = snapshots.threshold().unwrap_or_else(|| store.snapshot_every());
    if folded < u64::from(threshold) {
        return Ok(None);
    }
    match snapshots.encode(state) {
        Ok(json) => Ok(Some(NewSnapshot {
            key,
            command: CommandName::new(C::NAME).map_err(CommandError::Invalid)?,
            version: snapshots.number(),
            criteria: criteria.to_vec(),
            head,
            state: json,
        })),
        Err(error) => {
            tracing::warn!(command = C::NAME, %error, "the command's snapshot was not written");
            Ok(None)
        }
    }
}

/// Keeps `snapshot`, if there is one; a failure is logged, since a snapshot only saves time.
///
/// It is written whatever the run decided, but in a durable command's attempt on PostgreSQL it
/// joins the attempt's transaction, which a rejection or a failure rolls back.
// ponytail: a durable command that is always rejected never keeps a snapshot; write it after
// the attempt's transaction if such commands ever fold enough to matter.
async fn keep(store: &Store, context: &ContextName, snapshot: Option<NewSnapshot>) {
    if let Some(snapshot) = snapshot
        && let Err(error) = store.write_snapshot(context, &snapshot).await
    {
        tracing::warn!(command = %snapshot.command, %error, "the command's snapshot was not written");
    }
}

/// Appends what the command `decided` on the state read at `head`, on condition that nothing
/// `criteria` select was appended since; `None` when the condition failed.
///
/// # Errors
///
/// As [`execute`], but for a failed condition.
async fn run<R>(
    store: &Store,
    context: &ContextName,
    head: Position,
    decided: Result<Events, R>,
    criteria: Vec<Criterion>,
    metadata: &Metadata,
    key: Option<&AppendId>,
) -> Result<Option<Executed>, CommandError<R>> {
    let decided = decided.map_err(CommandError::Rejected)?;
    let decided = decided.into_new_events().map_err(CommandError::Invalid)?;
    if decided.is_empty() && key.is_none() {
        return Ok(Some(Executed {
            appended: Appended {
                first: head,
                next: head,
            },
            deduplicated: false,
        }));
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
            Ok(Some(Executed {
                appended,
                deduplicated: false,
            }))
        }
        Err(Error::ConditionFailed) => Ok(None),
        // With a receipt by now, a run of the same request appended other events under the
        // key since the check above: the key names one request, so its run answers this one.
        // Without one, an event is over the store's limits: the read above found the context,
        // and its head is the marker.
        Err(error @ Error::Invalid(_)) => {
            let earlier = match key {
                Some(key) => store.receipt(context, metadata.actor.as_ref(), key).await?,
                None => None,
            };
            match earlier {
                Some(appended) => Ok(Some(Executed {
                    appended,
                    deduplicated: true,
                })),
                None => Err(CommandError::Invalid(error)),
            }
        }
        Err(error) => Err(CommandError::Failed(error)),
    }
}
