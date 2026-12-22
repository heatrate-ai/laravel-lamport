//! [`Store`], the handle applications read and append through.

#[cfg(feature = "database-postgres")]
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use lamport_core::metrics::{APPEND_DURATION_SECONDS, INBOX_DEPTH, PROCESSOR_LAG_EVENTS, PROCESSOR_PARKED_EVENTS};
use lamport_core::{
    Actor, Append, AppendId, Appended, Attempted, Batch, Claimed, CommandId, ContextName, Criterion, DeadLetter, Error,
    Failure, FromSnapshot, Limits, MemoryEngine, Metadata, NewCommand, NewSnapshot, ParkedFailure, Position,
    ProcessorName, ProcessorStatus, Result, Selection, SnapshotKey, StoredEvent, Submitted, SubmittedCommand, Tag,
    TagKey, failures,
};

#[cfg(feature = "database-postgres")]
use crate::postgres::{self, ContextTables};

/// The engine a store runs on. Callers never see which one it is.
#[derive(Debug, Clone)]
enum Engine {
    Memory(Arc<MemoryEngine>),
    #[cfg(feature = "database-postgres")]
    Postgres(Arc<HashMap<ContextName, ContextTables>>),
}

/// The event store: reads events by criteria and appends events under conditions.
///
/// A `Store` is a cheap handle: clones share the same events. Each context has its own gap-free
/// positions, starting at zero.
#[derive(Debug, Clone)]
pub struct Store {
    engine: Engine,
    /// The clock the memory engine's times come from; the PostgreSQL engine reads Laravel's.
    clock: fn() -> SystemTime,
    limits: Limits,
    /// Whether the PostgreSQL engine's appends and submissions notify when they commit.
    notify: bool,
    /// How many events a command folds before it writes a snapshot, unless its decider says.
    snapshot_every: u32,
}

/// How many events a command folds before it writes a snapshot, unless configured.
const DEFAULT_SNAPSHOT_EVERY: u32 = 100;

impl Store {
    /// Returns a store that keeps its events in this process, for tests and development.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            engine: Engine::Memory(Arc::default()),
            clock: SystemTime::now,
            limits: Limits::default(),
            notify: true,
            snapshot_every: DEFAULT_SNAPSHOT_EVERY,
        }
    }

    /// Returns the store with the memory engine's times read from `clock`.
    ///
    /// Lamport's provider gives the memory store Laravel's clock, so the times of events, leases,
    /// and backoffs follow the application's time, travel in tests included. The `PostgreSQL`
    /// engine always reads Laravel's clock.
    #[doc(hidden)]
    #[must_use]
    pub fn __with_clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    /// Returns the store with `limits` on what it keeps in one event or durable command.
    ///
    /// Without this call, a store has the [default limits](Limits::default). Lamport's provider
    /// gives the application's store the configured ones.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the limits on what the store keeps in one event or durable command.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Returns the store with notifications on commit turned on or off.
    ///
    /// On PostgreSQL, an append notifies the channel `lamport_events`, and a durable command's
    /// submission the channel `lamport_commands`, with the context's name, in the transaction
    /// that writes it: PostgreSQL delivers the notification once that commits, and never if it
    /// rolls back. Queue workers listen for them to run processors and durable commands at once
    /// instead of at their next poll. A store notifies unless turned off; Lamport's provider gives
    /// the application's store the configured setting. The memory store has no one to notify.
    #[must_use]
    pub fn with_notifications(mut self, notify: bool) -> Self {
        self.notify = notify;
        self
    }

    /// Returns whether appends and submissions notify when they commit.
    #[must_use]
    pub const fn notifies(&self) -> bool {
        self.notify
    }

    /// Returns the store with commands writing a snapshot once they fold `events` events past
    /// their last one, unless their decider sets its own threshold. Zero counts as one.
    ///
    /// Without this call, the threshold is 100. Lamport's provider gives the application's store
    /// the configured one, `LAMPORT_SNAPSHOT_EVERY`. Only deciders that opt into snapshots write
    /// them.
    #[must_use]
    pub fn with_snapshot_every(mut self, events: u32) -> Self {
        self.snapshot_every = events.max(1);
        self
    }

    /// Returns how many events a command folds before it writes a snapshot, unless its decider
    /// sets its own threshold.
    #[must_use]
    pub const fn snapshot_every(&self) -> u32 {
        self.snapshot_every
    }

    /// Returns the context the PostgreSQL engine notifies of `context`'s writes, if it notifies.
    #[cfg(feature = "database-postgres")]
    fn notified<'a>(&self, context: &'a ContextName) -> Option<&'a ContextName> {
        self.notify.then_some(context)
    }

    /// Returns the commands submitted to `context` of a memory store, for the test helpers;
    /// `None` on `PostgreSQL`.
    #[doc(hidden)]
    #[must_use]
    pub fn __memory_submitted(&self, context: &ContextName) -> Option<Vec<SubmittedCommand>> {
        match &self.engine {
            Engine::Memory(engine) => Some(engine.submitted(context)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(_) => None,
        }
    }

    /// Returns a store on `PostgreSQL` that keeps each of `contexts` in its own tables.
    ///
    /// A context the store was not given is refused when it is read or appended to. The tables
    /// must exist: [`migration!`](https://docs.rs/laravel-lamport) creates them.
    ///
    /// Two contexts must not share a table. Tables are told apart by connection name, so build
    /// the store inside the application: there, a context on the default connection counts as
    /// on that connection's name. Two connection names for one database are not detected.
    ///
    /// Appends to a context take turns on a lock, which needs `READ COMMITTED`, PostgreSQL's
    /// default isolation level. Under `REPEATABLE READ` or `SERIALIZABLE`, an append that waits
    /// for another fails with [`Error::Storage`](lamport_core::Error::Storage), SQLSTATE 40001.
    ///
    /// # Examples
    ///
    /// ```
    /// use lamport::{ContextName, ContextTables, Store};
    ///
    /// let billing = ContextName::new("billing")?;
    /// let store = Store::postgres([
    ///     (ContextName::default(), ContextTables::new(&ContextName::default())?),
    ///     (billing.clone(), ContextTables::new(&billing)?),
    /// ])?;
    /// # Ok::<(), lamport::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a context is given twice, or if two tables, of one context or
    /// of two, have the same name on the same connection.
    #[cfg(feature = "database-postgres")]
    pub fn postgres(contexts: impl IntoIterator<Item = (ContextName, ContextTables)>) -> Result<Self> {
        let mut configured = HashMap::new();
        let mut claimed = HashSet::new();
        let default = default_connection_name();
        for (context, tables) in contexts {
            if configured.contains_key(&context) {
                return Err(Error::Invalid(format!("the context `{context}` is given twice")));
            }
            for (connection, table) in tables.names() {
                let connection = connection.or(default.as_ref());
                if !claimed.insert((connection.cloned(), table.clone())) {
                    return Err(Error::Invalid(format!(
                        "the table `{table}` is used by two contexts, or twice by one"
                    )));
                }
            }
            configured.insert(context, tables);
        }
        Ok(Self {
            engine: Engine::Postgres(Arc::new(configured)),
            clock: SystemTime::now,
            limits: Limits::default(),
            notify: true,
            snapshot_every: DEFAULT_SNAPSHOT_EVERY,
        })
    }

    /// Reads the events of `context` that `criteria` select, from position `from` on, at most
    /// `limit` of them, with the context's head.
    ///
    /// No criteria, or a criterion asking for nothing, select every event. The head is the
    /// position the next appended event gets; an append that should fail if anything it read
    /// changed uses it as its condition's marker.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine fails to read.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.read", skip_all, fields(context = %context, criteria = criteria.len(), from = %from))]
    pub async fn read(
        &self,
        context: &ContextName,
        criteria: &[Criterion],
        from: Position,
        limit: Option<usize>,
    ) -> Result<Selection> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.read(context, criteria, from, limit)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::read(tables(contexts, context)?, criteria, from, limit).await,
            ),
        }
    }

    /// Reads the snapshot `key` of `context` with the events `criteria` select from its head on,
    /// at most `limit` of them.
    ///
    /// Without the snapshot, or with one whose head is past the context's, the events are read
    /// from the first position. On `PostgreSQL`, the snapshot, the head, and the events come
    /// from one statement, so they agree. To read the events past a limit, [`read`](Self::read)
    /// on from the position after the last one.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine fails to read.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.read_from_snapshot", skip_all, fields(context = %context, criteria = criteria.len()))]
    pub async fn read_from_snapshot(
        &self,
        context: &ContextName,
        criteria: &[Criterion],
        key: &SnapshotKey,
        limit: Option<usize>,
    ) -> Result<FromSnapshot> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.read_from_snapshot(context, criteria, key, limit)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::read_from_snapshot(tables(contexts, context)?, criteria, key, limit).await,
            ),
        }
    }

    /// Keeps `snapshot` in `context`, replacing the one under its key unless that one is newer.
    ///
    /// Nothing is kept if personal data was [erased](Self::erase) since the snapshot's head, which
    /// its state can still hold.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine fails to write.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.write_snapshot", skip_all, fields(context = %context))]
    pub async fn write_snapshot(&self, context: &ContextName, snapshot: &NewSnapshot) -> Result<()> {
        match &self.engine {
            Engine::Memory(engine) => {
                engine.write_snapshot(context, snapshot, (self.clock)());
                Ok(())
            }
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::write_snapshot(tables(contexts, context)?, snapshot, laravel::now()).await,
            ),
        }
    }

    /// Appends events to `context`, unless the append's condition fails.
    ///
    /// The events get consecutive positions from the context's head. An append with an
    /// identifier is made at most once while its receipt is kept: repeated by the same actor, it is
    /// answered with the positions it got the first time, if it holds the same personal data or
    /// that data was erased since. See [`Store::prune_receipts`].
    ///
    /// An event's [personal data](lamport_core::NewEvent::personal) is kept apart from it, in the
    /// same transaction, and merged back into its payload by every read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ConditionFailed`](lamport_core::Error::ConditionFailed) if an event the
    /// condition's criteria select was appended at or after its marker, and
    /// [`Error::Invalid`](lamport_core::Error::Invalid) if the marker is past the head, an event is
    /// over the store's [limits](Store::limits), an event with personal data has a payload other
    /// than a JSON object, or the actor used the identifier before for other events.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application, and
    /// if the operating system gives no random bytes for an event's personal data reference.
    #[tracing::instrument(name = "lamport.append", skip_all, fields(context = %context, events = append.events.len()))]
    pub async fn append(&self, context: &ContextName, append: &Append) -> Result<Appended> {
        let started = Instant::now();
        let appended = match &self.engine {
            Engine::Memory(engine) => engine.append(context, append, self.limits, (self.clock)()),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::append(tables(contexts, context)?, append, self.limits, self.notified(context)).await,
            ),
        };
        let outcome = match &appended {
            Ok(_) => "appended",
            Err(Error::ConditionFailed) => "conflict",
            Err(_) => "failed",
        };
        metrics::histogram!(
            APPEND_DURATION_SECONDS,
            "context" => context.as_str().to_owned(),
            "outcome" => outcome,
        )
        .record(started.elapsed());
        appended
    }

    /// Returns the positions the append `actor` made to `context` under `id` got.
    ///
    /// It returns `None` once the receipt is pruned, and for an identifier only another actor
    /// used. Without an actor, it looks for an anonymous append.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine fails to read.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.receipt", skip_all, fields(context = %context))]
    pub async fn receipt(
        &self,
        context: &ContextName,
        actor: Option<&Actor>,
        id: &AppendId,
    ) -> Result<Option<Appended>> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.receipt(context, actor, id)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                named(context, postgres::receipt(tables(contexts, context)?, actor, id).await)
            }
        }
    }

    /// Submits a durable command to the inbox of `context`, once per actor and idempotency key.
    ///
    /// An actor's first submission under a key stores the command as pending, available now by
    /// Laravel's clock. A later one of theirs under the same key stores nothing and is answered
    /// with the first's identifier and current status, [`deduplicated`](Submitted::deduplicated).
    ///
    /// A command whose payload, or whose logged context values, are over the store's
    /// [limit](Store::limits) is refused before the inbox is read, even under a key submitted
    /// before.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if the command's payload or its
    /// logged context values are over the limit, or if the actor submitted the key before for
    /// another command (another name, or a payload of another JSON value), and
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.submit", skip_all, fields(context = %context, command = %command.name))]
    pub async fn submit(&self, context: &ContextName, command: &NewCommand) -> Result<Submitted> {
        self.limits.__check_command(command)?;
        match &self.engine {
            Engine::Memory(engine) => engine.submit(context, command, (self.clock)()),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::submit(tables(contexts, context)?, command, self.notified(context)).await,
            ),
        }
    }

    /// Claims the oldest available pending command of `context` for one attempt, under a lease.
    ///
    /// A pending command is available once its `available_at` has come, by Laravel's clock, and
    /// no unexpired lease holds it. The claim commits at once: it counts the attempt and holds
    /// the command for `lease`, so other workers skip it, and a worker that dies mid-attempt
    /// leaves it to be claimed again, on the next attempt, when the lease runs out. Workers
    /// claiming at once each take a different command. Returns `None` when no command is
    /// available.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if `lease` is zero or reaches past
    /// the latest time Laravel's clock holds,
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.claim", skip_all, fields(context = %context))]
    pub async fn claim(&self, context: &ContextName, lease: Duration) -> Result<Option<Claimed>> {
        match &self.engine {
            Engine::Memory(engine) => engine.claim(context, lease, (self.clock)()),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(context, postgres::claim(tables(contexts, context)?, lease).await),
        }
    }

    /// Runs `attempt` at the claimed command `claimed` of `context`, and marks it done in the same
    /// transaction.
    ///
    /// The transaction is on the context's connection, and what `attempt` writes through this
    /// store joins it, so the command's events and its completion commit together or not at
    /// all. The command is marked done only where its id and claims still match the claim: if
    /// its lease ran out and another worker claimed it again, everything rolls back, and that
    /// worker's attempt stands. A failed attempt rolls back too, leaving the command pending. So
    /// does one whose command had [personal data erased](Self::erase) while it ran, since what it
    /// wrote can hold that data; the memory engine, which has no transactions, erases it from what
    /// the attempt appended.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database
    /// fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.complete", skip_all, fields(context = %context, command = %claimed.id))]
    pub async fn complete<T, E>(
        &self,
        context: &ContextName,
        claimed: &Claimed,
        attempt: impl AsyncFnOnce() -> std::result::Result<T, E>,
    ) -> Result<Attempted<T, E>> {
        match &self.engine {
            // ponytail: the memory engine has no transactions, so an attempt whose lease ran out
            // and was claimed again meanwhile keeps what it appended, and the next attempt
            // appends again; leases run out only when a test moves the clock mid-attempt. For the
            // same reason, an attempt whose command had personal data erased meanwhile stays, and
            // the subject is erased again instead, from what it appended.
            Engine::Memory(engine) => {
                let attempted = match attempt().await {
                    Err(error) => Attempted::Failed(error),
                    Ok(value) if engine.mark_done(context, claimed) => Attempted::Done(value),
                    Ok(_) => Attempted::LeaseLost,
                };
                for subject in engine.erased(context, claimed) {
                    engine.erase(&subject, &Metadata::default(), self.limits, (self.clock)())?;
                }
                Ok(attempted)
            }
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::complete(tables(contexts, context)?, claimed, attempt).await,
            ),
        }
    }

    /// Records how an attempt at the claimed command `claimed` of `context` that did not succeed
    /// leaves it, and returns whether the claim still held.
    ///
    /// A rejection marks the command `rejected`. A retry leaves it pending, available again after
    /// its delay by Laravel's clock. A dead command is marked `dead` and gets a dead letter in the
    /// same statement; its row stays, so its idempotency key stays taken. Each releases the
    /// lease and keeps the error as the command's last. Nothing changes, and this returns `false`,
    /// if the command's id and claims no longer match the claim, because its lease ran out and
    /// another worker claimed it again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if a retry's delay reaches past
    /// the latest time Laravel's clock holds,
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.fail", skip_all, fields(context = %context, command = %claimed.id))]
    pub async fn fail(&self, context: &ContextName, claimed: &Claimed, failure: &Failure) -> Result<bool> {
        match &self.engine {
            Engine::Memory(engine) => engine.fail(context, claimed, failure, (self.clock)()),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::fail(tables(contexts, context)?, claimed, failure).await,
            ),
        }
    }

    /// Returns the dead letters of `context`, the earliest failure first.
    ///
    /// A command gets a dead letter when its last attempt fails; [`retry`](Self::retry) removes
    /// it. Each names the command and its last error, never its payload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database
    /// fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.dead_letters", skip_all, fields(context = %context))]
    pub async fn dead_letters(&self, context: &ContextName) -> Result<Vec<DeadLetter>> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.dead_letters(context)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(context, postgres::dead_letters(tables(contexts, context)?).await),
        }
    }

    /// Returns how many durable commands wait in the inbox of `context`.
    ///
    /// It counts the pending commands, whether they can run now or wait out a failed attempt's
    /// backoff, including those a worker holds, and records the count as
    /// [`INBOX_DEPTH`](lamport_core::metrics::INBOX_DEPTH). `lamport:work` and a tick in queue
    /// workers call it every 15 seconds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.inbox_depth", skip_all, fields(context = %context))]
    pub async fn inbox_depth(&self, context: &ContextName) -> Result<u64> {
        let depth = match &self.engine {
            Engine::Memory(engine) => engine.inbox_depth(context),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(context, postgres::inbox_depth(tables(contexts, context)?).await)?,
        };
        #[expect(
            clippy::cast_precision_loss,
            reason = "a gauge is a float; a depth past 2^53 commands rounds"
        )]
        let gauge = depth as f64;
        metrics::gauge!(INBOX_DEPTH, "context" => context.as_str().to_owned()).set(gauge);
        Ok(depth)
    }

    /// Makes the dead command `id` of `context` pending again, with all its attempts, and
    /// returns whether it was dead.
    ///
    /// One statement removes its dead letter and makes it available at once, by Laravel's clock,
    /// with no attempts counted, so a worker runs it again. A command
    /// that is not dead, or not in the inbox, is left as it is, and this returns `false`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database
    /// fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.retry", skip_all, fields(context = %context, command = %id))]
    pub async fn retry(&self, context: &ContextName, id: CommandId) -> Result<bool> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.retry(context, id, (self.clock)())),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(context, postgres::retry(tables(contexts, context)?, id).await),
        }
    }

    /// Applies one batch of the events `criteria` select after `processor`'s checkpoint in
    /// `context`, and advances the checkpoint, in one transaction on `PostgreSQL`.
    ///
    /// A missing checkpoint starts at the first event. The checkpoint is locked for the batch,
    /// and a worker that finds it locked applies nothing ([`Batch::Busy`]): one worker at a time
    /// applies a processor's events, in position order. The batch is at most `limit` selected
    /// events, read with the head in one snapshot. What `apply` writes on the context's
    /// connection joins the transaction, so it commits with the checkpoint, which moves past the
    /// last event if the batch is full, and otherwise to the head read. If `apply` fails, the
    /// batch rolls back and the checkpoint stays ([`Batch::Failed`]). The memory engine has no
    /// transactions: what a failed `apply` wrote stays, and only the checkpoint is kept.
    ///
    /// With `park_by`, the tag the read model is ordered by, a failing event doesn't hold up the
    /// rest. It is parked, as is every later event that shares one of its values of the tag, and the
    /// checkpoint moves on. `apply` gets the events together first, and if that fails, again one at a
    /// time, after what it wrote is undone; on the memory engine, always one at a time. The batch
    /// ends early ([`Batch::Stopped`]), keeping what came before, at an event without the tag that
    /// fails or that comes while anything is parked, and at a failure once 100 failed events are
    /// parked.
    ///
    /// A processor that parked events by one tag fails while `park_by` is another, or `None`,
    /// until it is rewound.
    ///
    /// A batch first tries again the parked events due by the store's clock, with those waiting
    /// behind them, and fills what room is left with new events. One that fails again waits twice
    /// as long, up to an hour.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) for a `limit` of zero, or if the
    /// processor parked events by another tag than `park_by`, and
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.process", skip_all, fields(context = %context, processor = %processor))]
    pub async fn process<E: fmt::Display>(
        &self,
        context: &ContextName,
        processor: &ProcessorName,
        criteria: &[Criterion],
        limit: usize,
        park_by: Option<&TagKey>,
        apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E> + Clone,
    ) -> Result<Batch<E>> {
        if limit == 0 {
            return Err(Error::Invalid(
                "a processor's batch must hold at least one event".to_owned(),
            ));
        }
        let batch = match &self.engine {
            Engine::Memory(engine) => {
                engine
                    .process(context, processor, criteria, limit, park_by, (self.clock)(), apply)
                    .await?
            }
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::process(tables(contexts, context)?, processor, criteria, limit, park_by, apply).await,
            )?,
        };
        if let Batch::Applied { to, head, .. } | Batch::Stopped { to, head, .. } = &batch {
            lag(context, processor, head.value().saturating_sub(to.value()));
        }
        Ok(batch)
    }

    /// Returns where `processor` is in `context`, and how many events it has parked.
    ///
    /// It reads what batches have committed, without waiting for one that is running.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.status", skip_all, fields(context = %context, processor = %processor))]
    pub async fn status(&self, context: &ContextName, processor: &ProcessorName) -> Result<ProcessorStatus> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.status(context, processor)),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(context, postgres::status(tables(contexts, context)?, processor).await),
        }
    }

    /// Returns the events `processor` parked in `context` because applying them failed, in
    /// position order, each with how many parked events wait for it.
    ///
    /// The events that only wait are counted, not listed. Nothing of an event's payload is read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.parked", skip_all, fields(context = %context, processor = %processor))]
    pub async fn parked(&self, context: &ContextName, processor: &ProcessorName) -> Result<Vec<ParkedFailure>> {
        let rows = match &self.engine {
            Engine::Memory(engine) => engine.parked(context, processor).await,
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::list_parked(tables(contexts, context)?, processor).await,
            )?,
        };
        Ok(failures(&rows))
    }

    /// Makes every event `processor` parked in `context` because applying it failed due at once,
    /// by Laravel's clock, and returns how many there were.
    ///
    /// The processor's next batch tries them again, first. Their attempts stay counted, so one
    /// that fails again waits as long as it would have.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.retry_parked", skip_all, fields(context = %context, processor = %processor))]
    pub async fn retry_parked(&self, context: &ContextName, processor: &ProcessorName) -> Result<usize> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.retry_parked(context, processor, (self.clock)()).await),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::retry_parked(tables(contexts, context)?, processor).await,
            ),
        }
    }

    /// Reads where `processor` is in `context`, as [`status`](Self::status) does, and records how
    /// far behind it is and how many events it has parked, as the gauges
    /// [`PROCESSOR_LAG_EVENTS`](lamport_core::metrics::PROCESSOR_LAG_EVENTS) and
    /// [`PROCESSOR_PARKED_EVENTS`](lamport_core::metrics::PROCESSOR_PARKED_EVENTS). A tick in queue
    /// workers calls it every 15 seconds, so the lag rises for a processor whose batches fail.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.measure", skip_all, fields(context = %context, processor = %processor))]
    pub async fn measure(&self, context: &ContextName, processor: &ProcessorName) -> Result<ProcessorStatus> {
        let status = self.status(context, processor).await?;
        lag(context, processor, status.behind());
        #[expect(
            clippy::cast_precision_loss,
            reason = "a gauge is a float; a count past 2^53 events rounds"
        )]
        let parked = status.failed.saturating_add(status.waiting) as f64;
        metrics::gauge!(
            PROCESSOR_PARKED_EVENTS,
            "context" => context.as_str().to_owned(),
            "processor" => processor.as_str().to_owned()
        )
        .set(parked);
        Ok(status)
    }

    /// Empties `processor`'s read model with `reset` and sets its checkpoint in `context` back
    /// to the first event, in one transaction on `PostgreSQL`.
    ///
    /// The processor's parked events go too, since it applies them again from the first event.
    ///
    /// The checkpoint is locked first, so a rewind waits for a worker's batch to end, and no
    /// batch starts until the rewind commits. What `reset` writes on the context's connection
    /// joins the transaction: if `reset` fails, it returns its error inside `Ok` and nothing
    /// changes. A missing checkpoint is created at the first event. On the memory engine, what a
    /// failed `reset` wrote stays; only the checkpoint is kept.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.rewind", skip_all, fields(context = %context, processor = %processor))]
    pub async fn rewind<E>(
        &self,
        context: &ContextName,
        processor: &ProcessorName,
        reset: impl AsyncFnOnce() -> std::result::Result<(), E>,
    ) -> Result<std::result::Result<(), E>> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.rewind(context, processor, reset).await),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => named(
                context,
                postgres::rewind(tables(contexts, context)?, processor, reset).await,
            ),
        }
    }

    /// Removes the append receipts older than `window` from every context, and returns how many.
    ///
    /// Once its receipt is gone, an append repeated under its identifier is appended again.
    /// Keep the window longer than any append may be retried. Age is measured by Laravel's clock,
    /// so this needs an application. The memory engine keeps its receipts for the life of the
    /// process and removes none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if `window` reaches back past the
    /// earliest time Laravel's clock holds, and
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.prune_receipts", skip_all)]
    #[cfg_attr(
        not(feature = "database-postgres"),
        expect(unused_variables, reason = "only the PostgreSQL engine prunes")
    )]
    pub async fn prune_receipts(&self, window: Duration) -> Result<u64> {
        match &self.engine {
            Engine::Memory(_) => Ok(0),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                let before = laravel::now()
                    .checked_sub(window)
                    .map_err(|error| Error::Invalid(format!("the receipt window is too long: {error}")))?;
                let mut pruned = 0;
                for (context, tables) in contexts.iter() {
                    pruned += named(context, postgres::prune_receipts(tables, before.clone()).await)?;
                }
                Ok(pruned)
            }
        }
    }
}

impl Store {
    /// Removes the durable commands that finished more than `window` ago from every context's
    /// inbox, and returns how many.
    ///
    /// A command is finished once it is done or rejected. A dead one stays until it is retried,
    /// and a pending one until it runs. A command's personal data goes with it; kept on a
    /// [connection of its own](crate::ContextTables::personal_connection), it is left for
    /// [`prune_personal`](Self::prune_personal). Once a command is gone, a repeat under its
    /// idempotency key is submitted again, so keep the window longer than any client retries a
    /// request. Age is measured by Laravel's clock, so this needs an application. The memory
    /// engine keeps its inbox for the life of the process and removes none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if `window` reaches back past the
    /// earliest time Laravel's clock holds, and
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.prune_commands", skip_all)]
    #[cfg_attr(
        not(feature = "database-postgres"),
        expect(unused_variables, reason = "only the PostgreSQL engine prunes")
    )]
    pub async fn prune_commands(&self, window: Duration) -> Result<u64> {
        match &self.engine {
            Engine::Memory(_) => Ok(0),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                let before = laravel::now()
                    .checked_sub(window)
                    .map_err(|error| Error::Invalid(format!("the receipt window is too long: {error}")))?;
                let mut pruned = 0;
                for (context, tables) in contexts.iter() {
                    pruned += named(context, postgres::prune_commands(tables, before.clone()).await)?;
                }
                Ok(pruned)
            }
        }
    }
}

impl Store {
    /// Removes, from every context, the snapshots not written within `window`, and returns how
    /// many.
    ///
    /// A snapshot in use is written again as its command folds new events; one pruned is written
    /// again by the next run that folds enough of them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if `window` reaches back past the
    /// earliest time the clock holds, and [`Error::Storage`](lamport_core::Error::Storage) if
    /// the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.prune_snapshots", skip_all)]
    pub async fn prune_snapshots(&self, window: Duration) -> Result<u64> {
        match &self.engine {
            Engine::Memory(engine) => {
                let before = (self.clock)()
                    .checked_sub(window)
                    .ok_or_else(|| Error::Invalid("the snapshot window is too long".to_owned()))?;
                Ok(engine.prune_snapshots(before))
            }
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                let before = laravel::now()
                    .checked_sub(window)
                    .map_err(|error| Error::Invalid(format!("the snapshot window is too long: {error}")))?;
                let mut pruned = 0;
                for (context, tables) in contexts.iter() {
                    pruned += named(context, postgres::prune_snapshots(tables, before.clone()).await)?;
                }
                Ok(pruned)
            }
        }
    }
}

impl Store {
    /// Erases the personal data of `subject` in every context, and returns how many events' and
    /// durable commands' data it erased.
    ///
    /// Each event keeps its other fields and its tags, so the subject's tag still selects it, and
    /// its personal fields of that subject read as [`Personal::Erased`](lamport_core::Personal).
    /// A durable command that had not run yet settles as dead when a worker claims it, without
    /// running, since it can't run as it was submitted.
    /// In each context that held some of the subject's data, every snapshot is deleted, since a
    /// state can hold the data of people its criteria don't name, and
    /// [`PersonalDataErased`](lamport_core::PersonalDataErased) is appended with `metadata`, so
    /// processors can delete their copies. Erasing again erases only data written since, and
    /// appends nothing when there is none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.erase", skip_all, fields(subject = %subject.key, erased = tracing::field::Empty))]
    pub async fn erase(&self, subject: &Tag, metadata: &Metadata) -> Result<u64> {
        let erased = match &self.engine {
            Engine::Memory(engine) => engine.erase(subject, metadata, self.limits, (self.clock)())?,
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                let mut erased = 0;
                for (context, tables) in contexts.iter() {
                    let erase = postgres::erase(tables, subject, metadata, self.limits, self.notified(context));
                    erased += named(context, erase.await)?;
                }
                erased
            }
        };
        tracing::Span::current().record("erased", erased);
        Ok(erased)
    }

    /// Removes, from every context, the personal data written more than `window` ago that no
    /// event refers to, and returns how many rows, one per event and subject.
    ///
    /// Only personal data kept on a [connection of its
    /// own](crate::ContextTables::personal_connection) can lose its event: it is written and
    /// committed before the append, which may then fail or roll back. Keep the window longer than
    /// an append takes, durable commands' included. Beside the events, and on the memory engine,
    /// personal data commits with its events, and none is removed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if `window` reaches back past the
    /// earliest time Laravel's clock holds, and
    /// [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
    ///
    /// # Panics
    ///
    /// On the `PostgreSQL` engine, panics outside an application context, such as in a task
    /// spawned with `tokio::spawn`, since it reaches the database through the application.
    #[tracing::instrument(name = "lamport.prune_personal", skip_all)]
    #[cfg_attr(
        not(feature = "database-postgres"),
        expect(unused_variables, reason = "only the PostgreSQL engine prunes")
    )]
    pub async fn prune_personal(&self, window: Duration) -> Result<u64> {
        match &self.engine {
            Engine::Memory(_) => Ok(0),
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => {
                let before = laravel::now()
                    .checked_sub(window)
                    .map_err(|error| Error::Invalid(format!("the personal data window is too long: {error}")))?;
                let mut pruned = 0;
                for (context, tables) in contexts.iter() {
                    pruned += named(context, postgres::prune_personal(tables, before.clone()).await)?;
                }
                Ok(pruned)
            }
        }
    }
}

/// Returns the tables of `context`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the store was not given the context.
#[cfg(feature = "database-postgres")]
fn tables<'a>(contexts: &'a HashMap<ContextName, ContextTables>, context: &ContextName) -> Result<&'a ContextTables> {
    contexts
        .get(context)
        .ok_or_else(|| Error::Invalid(format!("the context `{context}` is not configured")))
}

/// Returns `result` with `context` named in a failure that says a context's tables are missing
/// or older than this version of Lamport.
///
/// # Errors
///
/// Returns the error of `result`.
#[cfg(feature = "database-postgres")]
fn named<T>(context: &ContextName, result: Result<T>) -> Result<T> {
    result.map_err(|error| postgres::naming(context, error))
}

/// Returns the name of the default connection, inside an application whose default connection
/// is registered.
#[cfg(feature = "database-postgres")]
fn default_connection_name() -> Option<String> {
    laravel::context::Context::current()?;
    laravel::db::default_connection()
        .ok()
        .map(|connection| connection.name().to_owned())
}

/// Records that `processor` is `behind` events behind the head of `context`, as the gauge
/// [`PROCESSOR_LAG_EVENTS`].
fn lag(context: &ContextName, processor: &ProcessorName, behind: u64) {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a gauge is a float; a lag past 2^53 events rounds"
    )]
    let behind = behind as f64;
    metrics::gauge!(
        PROCESSOR_LAG_EVENTS,
        "context" => context.as_str().to_owned(),
        "processor" => processor.as_str().to_owned(),
    )
    .set(behind);
}
