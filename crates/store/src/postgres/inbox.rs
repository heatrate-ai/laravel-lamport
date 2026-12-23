//! The inbox of durable commands: submitting, once per actor and idempotency key, and claiming
//! under a lease.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::time::{Duration, SystemTime};

use lamport_core::{
    Actor, AppendId, Attempted, Claimed, CommandId, CommandName, CommandStatus, ContextName, CorrelationId, DeadLetter,
    Error, Failure, NewCommand, Payload, Result, Submitted, TagKey, TraceContext, TraceParent,
};

use laravel::time::Timestamp;
use serde_json::Value;

use super::ContextTables;
use super::listen::Channel;
use super::personal::{
    self, COLUMNS, erased_apart, erased_subject, fetch_apart, reference, same_personal, write_apart,
};
use super::read::{merged, personal_of};
use super::statement::{Statement, connection, storage};

/// Submits `command` to the inbox in `tables`, once per actor and idempotency key.
///
/// The insert skips a key the inbox holds from the same actor; a later statement then reads the
/// row that holds it, since under `READ COMMITTED` a statement does not see a row a concurrent
/// submission committed after the statement began, as the insert's skip may have waited for.
/// With `notify`, a command inserted notifies the commands channel with the context's name, which
/// PostgreSQL delivers once the insert commits; a repeat notifies nothing.
///
/// The command's personal data is inserted with it, under its reference. Kept on another
/// connection, it is written and committed there first, so a command never refers to data that
/// is missing; a repeat leaves its copy referred to by nothing, for pruning.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if its actor submitted the key before for another command (another
/// name, payload, or personal data), and [`Error::Storage`] if the database fails.
pub(crate) async fn submit(
    tables: &ContextTables,
    command: &NewCommand,
    notify: Option<&ContextName>,
) -> Result<Submitted> {
    let reference = reference(&command.personal);
    if let Some(reference) = &reference {
        write_apart(
            tables,
            std::iter::once((reference, command.personal.as_slice())),
            laravel::now(),
        )
        .await?;
    }
    let connection = connection(tables)?;
    let inserted = insert(tables, command, reference.as_deref(), notify)
        .on(&connection)
        .select_one_as::<(i64, bool)>()
        .await
        .map_err(storage)?;
    if let Some((id, _)) = inserted {
        return Ok(Submitted {
            id: CommandId::new(id),
            status: CommandStatus::Pending,
            deduplicated: false,
        });
    }
    let Some((id, status, same, mut personal)) = earlier(tables, command)
        .on(&connection)
        .select_one_as::<(i64, String, bool, Option<String>)>()
        .await
        .map_err(storage)?
    else {
        // ponytail: a repeat that finds its command just as the daily prune removes it fails
        // here, once, and its next try submits the command again. Insert again in place of
        // failing if that ever shows.
        lamport_core::internal!(
            "the inbox skipped the key {} but holds no command under it",
            command.key
        );
    };
    fetch_apart(tables, std::iter::once(&mut personal)).await?;
    if !(same && same_personal(personal.as_deref(), &command.personal)?) {
        return Err(Error::Invalid(format!(
            "the idempotency key {} was submitted before for another command",
            command.key
        )));
    }
    Ok(Submitted {
        id: CommandId::new(id),
        status: status.parse()?,
        deduplicated: true,
    })
}

/// Builds the insert of `command` as pending, available now, unless its key is taken, with its
/// personal data under `reference` when that is kept beside the commands.
///
/// It returns the new command's id, and a notification of `notify`'s context, if given, for
/// the row it inserts. `RETURNING` runs only for a row inserted, so a key already taken sends
/// none; `pg_notify` returns `void`, which the statement returns as a `false` it never reads.
fn insert(
    tables: &ContextTables,
    command: &NewCommand,
    reference: Option<&str>,
    notify: Option<&ContextName>,
) -> Statement {
    let mut insert = Statement::default();
    let reference = reference.map(|reference| format!("{}::uuid", insert.text(reference)));
    let actor = insert.optional_text(command.actor.as_ref().map(Actor::as_str));
    let key = insert.text(command.key.as_str());
    let name = insert.text(command.name.as_str());
    let payload = insert.text(command.payload.as_json());
    let correlation = insert.optional_text(command.correlation.as_ref().map(CorrelationId::as_str));
    let log_context = insert.text(Value::from(command.log_context.clone()).to_string());
    let trace = insert.optional_text(command.trace.as_ref().map(|trace| trace.parent.as_str()));
    let trace_state = insert.optional_text(command.trace.as_ref().and_then(|trace| trace.state.as_deref()));
    let now = insert.timestamp(laravel::now());
    let notified = match notify {
        Some(context) => format!(
            "pg_notify('{}', {}) IS NULL",
            Channel::Commands.name(),
            insert.text(context.as_str())
        ),
        None => "false".to_owned(),
    };
    let personal = match &reference {
        Some(reference) if tables.personal_apart().is_none() => {
            let rows: Vec<String> = command
                .personal
                .iter()
                .map(|entry| personal::row(&mut insert, reference, entry, &now))
                .collect();
            format!(
                r#", p AS (INSERT INTO "{}" {COLUMNS} SELECT * FROM (VALUES {}) v WHERE EXISTS (SELECT 1 FROM c))"#,
                tables.personal,
                rows.join(", ")
            )
        }
        _ => String::new(),
    };
    let reference = reference.as_deref().unwrap_or("NULL");
    insert.sql = format!(
        r#"WITH c AS (
               INSERT INTO "{}"
                   (actor, idempotency_key, name, payload, correlation, log_context, trace, trace_state, status,
                    attempts, available_at, created_at, updated_at, reference)
               VALUES ({actor}, {key}, {name}, {payload}::json, {correlation}, {log_context}::json, {trace},
                       {trace_state}, 'pending', 0, {now}, {now}, {now}, {reference})
               ON CONFLICT (actor, idempotency_key) DO NOTHING
               RETURNING id
           ){personal}
           SELECT id, {notified} FROM c"#,
        tables.commands
    );
    insert
}

/// Builds the read of the command under `command`'s actor and key.
///
/// It returns the id, the status, whether it is the same command: the same name, and a payload
/// of the same JSON value, whatever the order of its keys; and its personal data, as
/// [`personal_of`] returns it.
fn earlier(tables: &ContextTables, command: &NewCommand) -> Statement {
    let mut earlier = Statement::default();
    let actor = earlier.is("actor", command.actor.as_ref().map(Actor::as_str));
    let key = earlier.text(command.key.as_str());
    let name = earlier.text(command.name.as_str());
    let payload = earlier.text(command.payload.as_json());
    earlier.sql = format!(
        r#"SELECT c.id, c.status, c.name = {name} AND c.payload::jsonb = {payload}::jsonb, {personal}
           FROM "{}" c WHERE {actor} AND c.idempotency_key = {key}"#,
        tables.commands,
        personal = personal_of(tables, "c"),
    );
    earlier
}

/// The row of a claimed command: its id, actor, key, name, payload, correlation, log context,
/// trace, trace state, attempts, claims, and personal data, as [`personal_of`] returns it.
type ClaimedRow = (
    i64,
    Option<String>,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    i32,
    i32,
    Option<String>,
);

/// Claims the oldest available pending command in `tables` for one attempt, under `lease`.
///
/// One statement, committed at once: it locks the command with `SKIP LOCKED`, so workers
/// claiming at once each take another, counts the attempt, and holds the command until the lease
/// ends. A later statement that completes the attempt is fenced on `(id, claims)`, a count of
/// the command's claims that a retry, unlike its attempts, never resets.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `lease` is zero or too long for Laravel's clock, and
/// [`Error::Storage`] if the database fails.
pub(crate) async fn claim(tables: &ContextTables, lease: Duration) -> Result<Option<Claimed>> {
    if lease.is_zero() {
        return Err(Error::Invalid("a command's lease must be longer than zero".to_owned()));
    }
    let now = laravel::now();
    let until = now
        .checked_add(lease)
        .map_err(|error| Error::Invalid(format!("a command's lease is too long: {error}")))?;
    let mut claim = Statement::default();
    let now = claim.timestamp(now);
    let until = claim.timestamp(until);
    claim.sql = format!(
        r#"UPDATE "{commands}" c SET attempts = attempts + 1, claims = claims + 1, locked_until = {until}, updated_at = {now}
           WHERE c.id = (
               SELECT id FROM "{commands}"
               WHERE status = 'pending' AND available_at <= {now}
                 AND (locked_until IS NULL OR locked_until <= {now})
               ORDER BY available_at, id
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           RETURNING c.id, c.actor, c.idempotency_key, c.name, c.payload::text, c.correlation, c.log_context::text,
                     c.trace, c.trace_state, c.attempts, c.claims, {personal}"#,
        commands = tables.commands,
        personal = personal_of(tables, "c"),
    );
    let claimed = claim
        .on(&connection(tables)?)
        .select_one_as::<ClaimedRow>()
        .await
        .map_err(storage)?;
    let Some((
        id,
        actor,
        key,
        name,
        payload,
        correlation,
        log_context,
        trace,
        trace_state,
        attempts,
        claims,
        mut personal,
    )) = claimed
    else {
        return Ok(None);
    };
    fetch_apart(tables, std::iter::once(&mut personal)).await?;
    let attempts = u32::try_from(attempts)
        .map_err(|error| lamport_core::internal_err!("the command {id} has {attempts} attempts: {error}"))?;
    let claims = u32::try_from(claims)
        .map_err(|error| lamport_core::internal_err!("the command {id} has {claims} claims: {error}"))?;
    Ok(Some(Claimed {
        id: CommandId::new(id),
        actor: actor.map(Actor::new).transpose()?,
        key: AppendId::new(key)?,
        name: CommandName::new(name)?,
        payload: merged(Payload::from_json(payload)?, personal.as_deref())?,
        correlation: correlation.map(CorrelationId::new).transpose()?,
        log_context: serde_json::from_str(&log_context).map_err(|error| {
            lamport_core::internal_err!("the log context of the command {id} does not decode: {error}")
        })?,
        trace: trace
            .map(|parent| {
                TraceParent::new(parent).map(|parent| TraceContext {
                    parent,
                    state: trace_state,
                })
            })
            .transpose()?,
        attempts,
        claims,
    }))
}

/// Runs `attempt` in one transaction on the connection of `tables`, then marks `claimed` done in
/// it where its id and claims still match.
///
/// What the attempt writes on the connection joins the transaction, so it commits with the
/// command marked done, or not at all: a failed attempt rolls back, and so does one whose lease
/// another worker took over by claiming the command again.
///
/// So does one whose command had personal data erased since it was claimed, since what it wrote can
/// hold that data. An attempt that appended holds the head's lock, so an erase came before it, and
/// is seen here, or comes after it, and finds what it wrote. On another connection, the attempt's
/// data was written before this looks, so an erase it misses finds that data.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
pub(crate) async fn complete<T, E>(
    tables: &ContextTables,
    claimed: &Claimed,
    attempt: impl AsyncFnOnce() -> std::result::Result<T, E>,
) -> Result<Attempted<T, E>> {
    // Why the transaction rolled back, when the attempt or the fence did it rather than the
    // database.
    let mut ended = None;
    let slot = &mut ended;
    let committed = connection(tables)?
        .transaction(async move |tx| match attempt().await {
            Err(error) => {
                *slot = Some(Attempted::Failed(error));
                Err(laravel::Error::msg("the attempt failed"))
            }
            Ok(value) => {
                #[cfg(feature = "failure_injection")]
                fail::fail_point!(lamport_core::failpoints::BEFORE_DONE);
                let done = done(tables, claimed).within(tx);
                let Some((personal,)) = done.select_one_as::<(Option<String>,)>().await? else {
                    *slot = Some(Attempted::LeaseLost);
                    return Err(laravel::Error::msg("the attempt's lease was lost"));
                };
                let erased = match personal {
                    Some(reference) if tables.personal_apart().is_some() => erased_apart(tables, &reference).await?,
                    erased => erased,
                };
                if let Some(subject) = erased {
                    *slot = Some(Attempted::Erased(TagKey::new(subject)?));
                    return Err(laravel::Error::msg("the command's personal data was erased"));
                }
                Ok(value)
            }
        })
        .await;
    match (committed, ended) {
        (Ok(value), _) => Ok(Attempted::Done(value)),
        (Err(_), Some(ended)) => Ok(ended),
        (Err(error), None) => Err(error.downcast_ref::<Error>().cloned().unwrap_or_else(|| storage(error))),
    }
}

/// Builds the update that marks `claimed` done, where its id and claims still match.
///
/// It returns the key of a subject whose personal data in the command was erased, if there is one;
/// with the personal data on another connection, the command's reference to it instead.
fn done(tables: &ContextTables, claimed: &Claimed) -> Statement {
    let mut done = Statement::default();
    let now = done.timestamp(laravel::now());
    let id = done.integer(claimed.id.value());
    let claims = done.integer(i64::from(claimed.claims));
    let personal = if tables.personal_apart().is_some() {
        "c.reference::text".to_owned()
    } else {
        format!("({})", erased_subject(tables, "c.reference"))
    };
    done.sql = format!(
        r#"UPDATE "{}" c SET status = 'done', locked_until = NULL, updated_at = {now}
           WHERE c.id = {id} AND c.claims = {claims} AND c.status = 'pending' RETURNING {personal}"#,
        tables.commands
    );
    done
}

/// Records how an attempt at `claimed` that did not succeed leaves it, where its id and claims
/// still match, and returns whether they did.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if a retry's delay is too long for Laravel's clock, and
/// [`Error::Storage`] if the database fails.
pub(crate) async fn fail(tables: &ContextTables, claimed: &Claimed, failure: &Failure) -> Result<bool> {
    let now = laravel::now();
    let mut fail = Statement::default();
    let updated_at = fail.timestamp(now.clone());
    let id = fail.integer(claimed.id.value());
    let claims = fail.integer(i64::from(claimed.claims));
    let claim = format!("id = {id} AND claims = {claims} AND status = 'pending'");
    let commands = &tables.commands;
    fail.sql = match failure {
        Failure::Rejected(reason) => {
            let reason = fail.text(storable(reason));
            format!(
                r#"UPDATE "{commands}" SET status = 'rejected', last_error = {reason}, locked_until = NULL,
                       updated_at = {updated_at}
                   WHERE {claim}"#
            )
        }
        Failure::Retry { error, delay } => {
            let available_at = now
                .checked_add(*delay)
                .map_err(|error| Error::Invalid(format!("a command's backoff is too long: {error}")))?;
            let available_at = fail.timestamp(available_at);
            let error = fail.text(storable(error));
            format!(
                r#"UPDATE "{commands}" SET available_at = {available_at}, last_error = {error}, locked_until = NULL,
                       updated_at = {updated_at}
                   WHERE {claim}"#
            )
        }
        // One statement marks the command dead and writes its dead letter, so neither is ever
        // left without the other.
        Failure::Dead(error) => {
            let error = fail.text(storable(error));
            format!(
                r#"WITH dead AS (
                       UPDATE "{commands}" SET status = 'dead', last_error = {error}, locked_until = NULL,
                           updated_at = {updated_at}
                       WHERE {claim}
                       RETURNING id, attempts
                   )
                   INSERT INTO "{}" (command_id, attempts, error, failed_at)
                   SELECT id, attempts, {error}, {updated_at} FROM dead"#,
                tables.dead_letters
            )
        }
    };
    let failed = fail.on(&connection(tables)?).statement().await.map_err(storage)?;
    Ok(failed.rows_affected() == 1)
}

/// Returns the dead letters in `tables`, the earliest failure first, each with its command's
/// name.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
/// Returns `error` as `PostgreSQL`'s `text` holds it: without a NUL, which an error's message
/// may have.
fn storable(error: &str) -> String {
    error.replace('\0', "\u{fffd}")
}

/// Returns how many commands are pending, whether they can run now or not.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if the count is
/// negative.
pub(crate) async fn inbox_depth(tables: &ContextTables) -> Result<u64> {
    let count = Statement {
        sql: format!(r#"SELECT count(*) FROM "{}" WHERE status = 'pending'"#, tables.commands),
        binds: Vec::new(),
    };
    let (depth,) = count
        .on(&connection(tables)?)
        .select_one_as::<(i64,)>()
        .await
        .map_err(storage)?
        .unwrap_or((0,));
    u64::try_from(depth).map_err(|error| lamport_core::internal_err!("the inbox holds {depth} commands: {error}"))
}

/// Returns the dead letters, the earliest failure first.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
pub(crate) async fn dead_letters(tables: &ContextTables) -> Result<Vec<DeadLetter>> {
    let list = Statement {
        sql: format!(
            r#"SELECT d.command_id, c.name, d.attempts, d.error, d.failed_at
           FROM "{}" d JOIN "{}" c ON c.id = d.command_id
           ORDER BY d.failed_at, d.command_id"#,
            tables.dead_letters, tables.commands
        ),
        binds: Vec::new(),
    };
    let rows = list
        .on(&connection(tables)?)
        .select_as::<(i64, String, i32, String, Timestamp)>()
        .await
        .map_err(storage)?;
    rows.into_iter()
        .map(|(id, name, attempts, error, failed_at)| {
            Ok(DeadLetter {
                command: CommandId::new(id),
                name: CommandName::new(name)?,
                attempts: u32::try_from(attempts).map_err(|error| {
                    lamport_core::internal_err!("the dead command {id} has {attempts} attempts: {error}")
                })?,
                error,
                failed_at: SystemTime::try_from(failed_at).map_err(|error| {
                    lamport_core::internal_err!("the dead command {id} failed at {failed_at}: {error}")
                })?,
            })
        })
        .collect()
}

/// Makes the dead command `id` in `tables` pending again, available now with no attempts, and
/// removes its dead letter, in one statement; returns whether it was dead.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
pub(crate) async fn retry(tables: &ContextTables, id: CommandId) -> Result<bool> {
    let mut retry = Statement::default();
    let now = retry.timestamp(laravel::now());
    let id = retry.integer(id.value());
    // Both data-modifying parts run whatever the outer query reads, so the dead letter goes
    // with the command's revival or not at all.
    retry.sql = format!(
        r#"WITH retried AS (
               UPDATE "{}" SET status = 'pending', attempts = 0, available_at = {now}, locked_until = NULL,
                   updated_at = {now}
               WHERE id = {id} AND status = 'dead'
               RETURNING id
           ), removed AS (
               DELETE FROM "{}" WHERE command_id IN (SELECT id FROM retried)
           )
           SELECT count(*) FROM retried"#,
        tables.commands, tables.dead_letters
    );
    let retried = retry
        .on(&connection(tables)?)
        .select_one_as::<(i64,)>()
        .await
        .map_err(storage)?;
    Ok(matches!(retried, Some((1,))))
}
