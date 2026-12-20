//! The events a processor sets aside: what is parked, and a batch applied around it.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::fmt;
use std::time::{Duration, SystemTime};

use lamport_core::{
    Criterion, EventName, Parked, Parking, Position, ProcessorName, Result, Selection, StoredEvent, TagKey, TagValue,
    Walked, internal_err,
};
use laravel::db::Connection;

use super::ContextTables;
use super::statement::{Statement, connection, storage};

/// Applies a batch of a processor that parks by `key`, inside the batch's transaction.
///
/// The batch goes first through the parked events due to be tried again, and those waiting behind
/// them, then through the events `criteria` select from `from` on, at most `limit` in all. It
/// stores what it parks, and returns the outcome, with the new events read and how many there was
/// room for.
///
/// The events are first given to `apply` together, in one savepoint. If that fails, the savepoint
/// undoes what they wrote, without giving up the checkpoint's lock, and each is applied again in a
/// savepoint of its own: a failed event's writes are undone, and those of the others stay.
///
/// # Errors
///
/// Returns an error if the database fails, or a parked row does not decode.
pub(super) async fn apply<E: fmt::Display>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &TagKey,
    criteria: &[Criterion],
    from: Position,
    limit: usize,
    apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E> + Clone,
) -> Result<(Walked<E>, Selection, usize)> {
    let connection = connection(tables)?;
    let parking = parking(tables, processor, key, &connection).await?;
    let due = parking.due(limit);
    let retried = super::read::at(tables, &due).await?;
    let room = limit.saturating_sub(due.len());
    let selection = super::read::read(tables, criteria, from, Some(room)).await?;

    let mut ready = Vec::new();
    let mut walk = parking.clone().walk(&retried, &selection.events);
    while let Some(event) = walk.next_event() {
        ready.push(event);
        walk.settle(event, Ok(()));
    }
    let together = if ready.is_empty() {
        Ok(())
    } else {
        attempt(&connection, &ready, apply.clone()).await?
    };
    let walked = if together.is_ok() {
        walk.end()
    } else {
        let mut walk = parking.walk(&retried, &selection.events);
        while let Some(event) = walk.next_event() {
            let applied = attempt(&connection, &[event], apply.clone()).await?;
            walk.settle(event, applied);
        }
        walk.end()
    };

    if !walked.healed.is_empty() {
        unpark(tables, processor, &walked.healed)
            .on(&connection)
            .statement()
            .await
            .map_err(storage)?;
    }
    if !walked.parked.is_empty() || !walked.retried.is_empty() {
        park(tables, processor, key, walked.retried.iter().chain(&walked.parked))?
            .on(&connection)
            .statement()
            .await
            .map_err(storage)?;
    }
    Ok((walked, selection, room))
}

/// Gives `events` to `apply` in a savepoint of the open transaction, which undoes what it wrote if
/// it fails.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails, and the error of
/// `apply` inside `Ok`.
async fn attempt<E>(
    connection: &Connection,
    events: &[&StoredEvent],
    apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E>,
) -> Result<std::result::Result<(), E>> {
    // Why the savepoint rolled back, when `apply` did it rather than the database.
    let mut failed = None;
    let slot = &mut failed;
    let ended = connection
        .transaction(async move |_| {
            apply(events).await.map_err(|error| {
                *slot = Some(error);
                laravel::Error::msg("the processor failed to apply an event")
            })
        })
        .await;
    match (ended, failed) {
        (Ok(()), _) => Ok(Ok(())),
        (Err(_), Some(error)) => Ok(Err(error)),
        (Err(error), None) => Err(storage(error)),
    }
}

/// A parked row as read: position, the values as JSON, attempts, error, and next try in
/// microseconds since the epoch.
type Row = (i64, String, i32, Option<String>, Option<i64>);

/// Reads what `processor` has parked: every row, if one is due to be tried again by Laravel's
/// clock, and otherwise how many events failed and every value that others wait for.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails, and
/// [`Error::Internal`](lamport_core::Error::Internal) if a stored row does not decode.
async fn parking<'k>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &'k TagKey,
    connection: &Connection,
) -> Result<Parking<'k>> {
    let now = laravel::now();
    let at = SystemTime::try_from(now.timestamp())
        .map_err(|error| internal_err!("Laravel's clock is outside the system's: {error}"))?;
    let mut read = Statement::default();
    let of = read.text(processor.as_str());
    let due = read.timestamp(now);
    let parked = &tables.parked;
    read.sql = format!(
        r#"SELECT p.position, array_to_json(p.tag_values)::text, p.attempts, p.error,
                  (extract(epoch FROM p.retry_at) * 1000000)::bigint
           FROM "{parked}" p
           WHERE p.processor = {of}
             AND EXISTS (SELECT 1 FROM "{parked}" d WHERE d.processor = {of} AND d.retry_at <= {due})
           ORDER BY p.position"#
    );
    let rows = read.on(connection).select_as::<Row>().await.map_err(storage)?;
    if rows.is_empty() {
        return summary(tables, processor, key, at, connection).await;
    }
    let rows = rows
        .into_iter()
        .map(|row| decode(processor, row))
        .collect::<Result<Vec<_>>>()?;
    Ok(Parking::with_rows(key, rows, at))
}

/// Decodes a row `processor` parked.
///
/// # Errors
///
/// Returns [`Error::Internal`](lamport_core::Error::Internal) if the row does not decode.
fn decode(processor: &ProcessorName, (position, values, attempts, error, retry_at): Row) -> Result<Parked> {
    let undecoded = |what: &str, error: &dyn fmt::Display| {
        internal_err!("the {what} of the event `{processor}` parked at {position} do not decode: {error}")
    };
    let values: Vec<String> = serde_json::from_str(&values).map_err(|error| undecoded("values", &error))?;
    Ok(Parked {
        position: Position::new(u64::try_from(position).map_err(|error| undecoded("position", &error))?),
        values: values.into_iter().map(TagValue::new).collect::<Result<_>>()?,
        attempts: u32::try_from(attempts).map_err(|error| undecoded("attempts", &error))?,
        error,
        retry_at: retry_at
            .map(|micros| {
                u64::try_from(micros)
                    .map(|micros| SystemTime::UNIX_EPOCH + Duration::from_micros(micros))
                    .map_err(|error| undecoded("next try", &error))
            })
            .transpose()?,
    })
}

/// Reads every event `processor` parked, in position order, with its event's name.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails, and
/// [`Error::Internal`](lamport_core::Error::Internal) if a row does not decode.
pub(crate) async fn list(tables: &ContextTables, processor: &ProcessorName) -> Result<Vec<(Parked, EventName)>> {
    let mut read = Statement::default();
    let of = read.text(processor.as_str());
    read.sql = format!(
        r#"SELECT p.position, array_to_json(p.tag_values)::text, p.attempts, p.error,
                  (extract(epoch FROM p.retry_at) * 1000000)::bigint, e.name
           FROM "{}" p JOIN "{}" e ON e.position = p.position
           WHERE p.processor = {of}
           ORDER BY p.position"#,
        tables.parked, tables.events
    );
    let rows = read
        .on(&connection(tables)?)
        .select_as::<(i64, String, i32, Option<String>, Option<i64>, String)>()
        .await
        .map_err(storage)?;
    rows.into_iter()
        .map(|(position, values, attempts, error, retry_at, name)| {
            Ok((
                decode(processor, (position, values, attempts, error, retry_at))?,
                EventName::new(name)?,
            ))
        })
        .collect()
}

/// Makes every event `processor` parked because applying it failed due now, by Laravel's clock,
/// and returns how many there were.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
pub(crate) async fn retry(tables: &ContextTables, processor: &ProcessorName) -> Result<usize> {
    let mut retry = Statement::default();
    let now = retry.timestamp(laravel::now());
    let of = retry.text(processor.as_str());
    retry.sql = format!(
        r#"WITH due AS (
               UPDATE "{}" SET retry_at = {now} WHERE processor = {of} AND retry_at IS NOT NULL RETURNING 1
           )
           SELECT count(*) FROM due"#,
        tables.parked
    );
    let due = retry
        .on(&connection(tables)?)
        .scalar::<i64>()
        .await
        .map_err(storage)?
        .unwrap_or_default();
    usize::try_from(due).map_err(|error| internal_err!("a count of parked events is negative: {error}"))
}

/// Counts the events `processor` parked, failed or waiting.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails.
pub(crate) async fn count(tables: &ContextTables, processor: &ProcessorName) -> Result<u64> {
    let mut count = Statement::default();
    let of = count.text(processor.as_str());
    count.sql = format!(r#"SELECT count(*) FROM "{}" WHERE processor = {of}"#, tables.parked);
    let counted = count
        .on(&connection(tables)?)
        .scalar::<i64>()
        .await
        .map_err(storage)?
        .unwrap_or_default();
    u64::try_from(counted).map_err(|error| internal_err!("a count of parked events is negative: {error}"))
}

/// Reads how many events `processor` has parked because they failed, and every value that others
/// wait for, at `now`, when none is due.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails, and
/// [`Error::Internal`](lamport_core::Error::Internal) if a stored value does not decode.
async fn summary<'k>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &'k TagKey,
    now: SystemTime,
    connection: &Connection,
) -> Result<Parking<'k>> {
    let mut read = Statement::default();
    let of = read.text(processor.as_str());
    let parked = &tables.parked;
    read.sql = format!(
        r#"SELECT (SELECT count(*) FROM "{parked}" WHERE processor = {of} AND attempts > 0),
                  (SELECT COALESCE(jsonb_agg(DISTINCT v.value), '[]')::text
                   FROM "{parked}" p, unnest(p.tag_values) v (value) WHERE p.processor = {of})"#
    );
    let Some((failed, held)) = read
        .on(connection)
        .select_as::<(i64, String)>()
        .await
        .map_err(storage)?
        .into_iter()
        .next()
    else {
        return Err(internal_err!("the count of the events `{processor}` parked is missing"));
    };
    let failed = usize::try_from(failed)
        .map_err(|error| internal_err!("the processor `{processor}` has {failed} failed events: {error}"))?;
    let held: Vec<String> = serde_json::from_str(&held)
        .map_err(|error| internal_err!("the values `{processor}` parked by do not decode: {error}"))?;
    let held: Vec<TagValue> = held.into_iter().map(TagValue::new).collect::<Result<_>>()?;
    Ok(Parking::new(key, held, failed, now))
}

/// Builds the delete of every event `processor` parked, for a replay.
pub(super) fn forget(tables: &ContextTables, processor: &ProcessorName) -> Statement {
    let mut delete = Statement::default();
    let of = delete.text(processor.as_str());
    delete.sql = format!(r#"DELETE FROM "{}" WHERE processor = {of}"#, tables.parked);
    delete
}

/// Builds the delete of the rows of the events `processor` applied after all.
fn unpark(tables: &ContextTables, processor: &ProcessorName, healed: &[Position]) -> Statement {
    let mut delete = Statement::default();
    let of = delete.text(processor.as_str());
    let list: Vec<String> = healed.iter().map(ToString::to_string).collect();
    let list = delete.text(list.join(","));
    delete.sql = format!(
        r#"DELETE FROM "{}" WHERE processor = {of} AND position = ANY(string_to_array({list}, ',')::bigint[])"#,
        tables.parked
    );
    delete
}

/// Builds the upsert of `events`, which `processor` parked by `key`: the new ones, and those it
/// tried again, with their attempts, error, and next try.
///
/// # Errors
///
/// Returns [`Error::Internal`](lamport_core::Error::Internal) if the rows do not encode.
fn park<'p>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &TagKey,
    events: impl Iterator<Item = &'p Parked>,
) -> Result<Statement> {
    let rows = events
        .map(|event| {
            let retry_at = event
                .retry_at
                .map(|at| {
                    at.duration_since(SystemTime::UNIX_EPOCH)
                        .map_err(|error| internal_err!("a parked event's next try is before 1970: {error}"))
                        .and_then(|since| {
                            i64::try_from(since.as_micros())
                                .map_err(|error| internal_err!("a parked event's next try is too late: {error}"))
                        })
                })
                .transpose()?;
            Ok(serde_json::json!({
                "position": event.position.value(),
                "tag_values": event.values.iter().map(TagValue::as_str).collect::<Vec<_>>(),
                "attempts": event.attempts,
                // PostgreSQL's text holds no NUL, and an error's message may have one.
                "error": event.error.as_ref().map(|error| error.replace('\0', "\u{fffd}")),
                "retry_at": retry_at,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let rows =
        serde_json::to_string(&rows).map_err(|error| internal_err!("the parked events do not encode: {error}"))?;

    let mut upsert = Statement::default();
    let processor = upsert.text(processor.as_str());
    let key = upsert.text(key.as_str());
    let rows = upsert.text(rows);
    upsert.sql = format!(
        r#"INSERT INTO "{}" (processor, position, tag_key, tag_values, attempts, error, retry_at)
           SELECT {processor}, position, {key}, tag_values, attempts, error,
                  TIMESTAMPTZ 'epoch' + retry_at * INTERVAL '1 microsecond'
           FROM jsonb_to_recordset({rows}::jsonb)
               AS r (position bigint, tag_values text[], attempts integer, error text, retry_at bigint)
           ON CONFLICT (processor, position) DO UPDATE
               SET attempts = EXCLUDED.attempts, error = EXCLUDED.error, retry_at = EXCLUDED.retry_at"#,
        tables.parked
    );
    Ok(upsert)
}
