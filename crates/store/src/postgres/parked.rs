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
use std::time::Duration;

use lamport_core::{Parked, Parking, ProcessorName, Result, StoredEvent, TagKey, TagValue, Walked, internal_err};
use laravel::db::Connection;

use super::ContextTables;
use super::statement::{Statement, connection, storage};

/// How long a failed event waits before it is tried again.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// Applies `events` to the read model of a processor that parks by `key`, inside the batch's
/// transaction, and stores what it parks.
///
/// The events that wait for nothing are first given to `apply` together, in one savepoint. If that
/// fails, the savepoint undoes what they wrote, without giving up the checkpoint's lock, and
/// each is applied again in a savepoint of its own: a failed event's writes are undone, and those
/// of the others stay.
///
/// # Errors
///
/// Returns an error if the database fails, or a parked row does not decode.
pub(super) async fn apply<E: fmt::Display>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &TagKey,
    events: &[StoredEvent],
    apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E> + Clone,
) -> Result<Walked<E>> {
    if events.is_empty() {
        return Ok(Walked::all(0));
    }
    let connection = connection(tables)?;
    let parking = parking(tables, processor, key, &connection).await?;

    let mut ready = Vec::new();
    let mut walk = parking.clone().walk(events);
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
        let mut walk = parking.walk(events);
        while let Some(event) = walk.next_event() {
            let applied = attempt(&connection, &[event], apply.clone()).await?;
            walk.settle(event, applied);
        }
        walk.end()
    };

    if !walked.parked.is_empty() {
        insert(tables, processor, key, &walked.parked)?
            .on(&connection)
            .statement()
            .await
            .map_err(storage)?;
    }
    Ok(walked)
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

/// Reads what `processor` has parked: how many events failed, and every value that others wait for.
///
/// # Errors
///
/// Returns [`Error::Storage`](lamport_core::Error::Storage) if the database fails, and
/// [`Error::Internal`](lamport_core::Error::Internal) if a stored value does not decode.
async fn parking<'k>(
    tables: &ContextTables,
    processor: &ProcessorName,
    key: &'k TagKey,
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
    Ok(Parking::new(key, held, failed))
}

/// Builds the insert of `events`, which `processor` parked by `key`: a failed one after its first
/// attempt, due again after [`RETRY_DELAY`].
///
/// # Errors
///
/// Returns [`Error::Internal`](lamport_core::Error::Internal) if the rows do not encode, or Laravel's
/// clock ends before the next attempt.
fn insert(tables: &ContextTables, processor: &ProcessorName, key: &TagKey, events: &[Parked]) -> Result<Statement> {
    let rows: Vec<serde_json::Value> = events
        .iter()
        .map(|event| {
            serde_json::json!({
                "position": event.position.value(),
                "tag_values": event.values.iter().map(TagValue::as_str).collect::<Vec<_>>(),
                // PostgreSQL's text holds no NUL, and an error's message may have one.
                "error": event.error.as_ref().map(|error| error.replace('\0', "\u{fffd}")),
            })
        })
        .collect();
    let rows =
        serde_json::to_string(&rows).map_err(|error| internal_err!("the parked events do not encode: {error}"))?;
    let retry_at = laravel::now()
        .checked_add(RETRY_DELAY)
        .map_err(|error| internal_err!("a parked event's next attempt is past the clock's end: {error}"))?;

    let mut insert = Statement::default();
    let processor = insert.text(processor.as_str());
    let key = insert.text(key.as_str());
    let retry_at = insert.timestamp(retry_at);
    let rows = insert.text(rows);
    insert.sql = format!(
        r#"INSERT INTO "{}" (processor, position, tag_key, tag_values, attempts, error, retry_at)
           SELECT {processor}, position, {key}, tag_values, CASE WHEN error IS NULL THEN 0 ELSE 1 END, error,
                  CASE WHEN error IS NULL THEN NULL ELSE {retry_at} END
           FROM jsonb_to_recordset({rows}::jsonb) AS r (position bigint, tag_values text[], error text)"#,
        tables.parked
    );
    Ok(insert)
}
