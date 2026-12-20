//! Event processors' checkpoints: one batch applied and its checkpoint advanced, in one
//! transaction.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::fmt;

use lamport_core::{
    Batch, Criterion, Error, Position, ProcessorName, ProcessorStatus, Result, StoredEvent, TagKey, Walked, check_tag,
};

use super::statement::{Statement, bigint, connection, storage};
use super::{ContextTables, parked};

/// Applies one batch of the events `criteria` select after `processor`'s checkpoint in
/// `tables`, and advances the checkpoint, in one transaction on the tables' connection.
///
/// A statement of its own first creates a missing checkpoint at the first event, so a worker
/// never waits on another's batch to find the row. The batch then locks the checkpoint with
/// `SKIP LOCKED`, and is [`Batch::Busy`] if another worker holds it. It reads at most `limit`
/// selected events from the checkpoint, with the head, in one snapshot, gives them to `apply`,
/// and moves the checkpoint past the last one if the batch is full, and otherwise to the head:
/// positions become visible in commit order, so no event before the head is still to come.
///
/// With the tag `park_by`, the events that fail are parked in the same transaction, as
/// [`parked::apply`] says.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if a stored
/// checkpoint is negative or a parked row does not decode.
pub(crate) async fn process<E: fmt::Display>(
    tables: &ContextTables,
    processor: &ProcessorName,
    criteria: &[Criterion],
    limit: usize,
    park_by: Option<&TagKey>,
    apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E> + Clone,
) -> Result<Batch<E>> {
    let connection = connection(tables)?;
    start(tables, processor)
        .on(&connection)
        .statement()
        .await
        .map_err(storage)?;
    // Why the transaction rolled back, when `apply` did it rather than the database.
    let mut failed = None;
    let slot = &mut failed;
    let committed = connection
        .transaction(async move |tx| {
            let locked = lock(tables, processor)
                .within(tx)
                .select_as::<(i64, Option<String>)>()
                .await?;
            let Some((from, parked_by)) = locked.into_iter().next() else {
                return Ok(None);
            };
            check_tag(processor, parked_by.as_deref(), park_by)?;
            let from = position(from)?;
            let (walked, selection, room) = if let Some(key) = park_by {
                parked::apply(tables, processor, key, criteria, from, limit, apply).await?
            } else {
                let selection = super::read::read(tables, criteria, from, Some(limit)).await?;
                let events: Vec<&StoredEvent> = selection.events.iter().collect();
                if let Err(error) = apply(&events).await {
                    *slot = Some(error);
                    return Err(laravel::Error::msg("the processor failed to apply its batch"));
                }
                (Walked::all(events.len()), selection, limit)
            };
            let to = walked.checkpoint(from, &selection, room);
            #[cfg(feature = "failure_injection")]
            fail::fail_point!(lamport_core::failpoints::BEFORE_CHECKPOINT);
            if to != from {
                advance(tables, processor, to).within(tx).statement().await?;
            }
            Ok(Some(walked.batch(from, to, selection.head)))
        })
        .await;
    match (committed, failed) {
        (Ok(Some(batch)), _) => Ok(batch),
        (Ok(None), _) => Ok(Batch::Busy),
        (Err(_), Some(error)) => Ok(Batch::Failed(error)),
        (Err(error), None) => Err(error.downcast_ref::<Error>().cloned().unwrap_or_else(|| storage(error))),
    }
}

/// Empties `processor`'s read model with `reset` and sets its checkpoint in `tables` to the
/// first event, in one transaction on the tables' connection.
///
/// The checkpoint is locked without `SKIP LOCKED`, so the rewind waits for a worker's batch to
/// end. If `reset` fails, nothing changes and its error is returned inside `Ok`.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
pub(crate) async fn rewind<E>(
    tables: &ContextTables,
    processor: &ProcessorName,
    reset: impl AsyncFnOnce() -> std::result::Result<(), E>,
) -> Result<std::result::Result<(), E>> {
    let connection = connection(tables)?;
    start(tables, processor)
        .on(&connection)
        .statement()
        .await
        .map_err(storage)?;
    // Why the transaction rolled back, when `reset` did it rather than the database.
    let mut failed = None;
    let slot = &mut failed;
    let committed = connection
        .transaction(async move |tx| {
            // Without SKIP LOCKED: the rewind waits for a worker's batch to end.
            hold(tables, processor).within(tx).statement().await?;
            if let Err(error) = reset().await {
                *slot = Some(error);
                return Err(laravel::Error::msg("the processor failed to reset its read model"));
            }
            advance(tables, processor, Position::ZERO)
                .within(tx)
                .statement()
                .await?;
            parked::forget(tables, processor).within(tx).statement().await?;
            Ok(())
        })
        .await;
    match (committed, failed) {
        (Ok(()), _) => Ok(Ok(())),
        (Err(_), Some(error)) => Ok(Err(error)),
        (Err(error), None) => Err(error.downcast_ref::<Error>().cloned().unwrap_or_else(|| storage(error))),
    }
}

/// Reads where `processor` is in `tables`, with the context's head and how many events it parked,
/// failed and waiting, as committed; a batch running meanwhile holds up nothing.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if a stored value is
/// negative or the head is missing.
pub(crate) async fn status(tables: &ContextTables, processor: &ProcessorName) -> Result<ProcessorStatus> {
    let mut read = Statement::default();
    let of = read.text(processor.as_str());
    let (head, checkpoints, parked) = (&tables.head, &tables.checkpoints, &tables.parked);
    read.sql = format!(
        r#"SELECT h.next_position,
                  COALESCE((SELECT c.position FROM "{checkpoints}" c WHERE c.processor = {of}), 0),
                  (SELECT count(*) FROM "{parked}" p WHERE p.processor = {of} AND p.attempts > 0),
                  (SELECT count(*) FROM "{parked}" p WHERE p.processor = {of} AND p.attempts = 0)
           FROM "{head}" h"#
    );
    let Some((head, at, failed, waiting)) = read
        .on(&connection(tables)?)
        .select_as::<(i64, i64, i64, i64)>()
        .await
        .map_err(storage)?
        .into_iter()
        .next()
    else {
        return Err(Error::Internal(format!("the head of `{head}` is missing")));
    };
    let count = |counted: i64| {
        u64::try_from(counted)
            .map_err(|error| Error::Internal(format!("a count of parked events is negative: {error}")))
    };
    Ok(ProcessorStatus {
        position: position(at)?,
        head: u64::try_from(head)
            .map(Position::new)
            .map_err(|error| Error::Internal(format!("a stored head is negative: {error}")))?,
        failed: count(failed)?,
        waiting: count(waiting)?,
    })
}

/// Builds the read of `processor`'s checkpoint that locks it, skipping it if another worker's batch
/// holds it, with the tag of the events it parked, if any.
fn lock(tables: &ContextTables, processor: &ProcessorName) -> Statement {
    let mut lock = Statement::default();
    let processor = lock.text(processor.as_str());
    lock.sql = format!(
        r#"SELECT c.position, (SELECT p.tag_key FROM "{}" p WHERE p.processor = c.processor LIMIT 1)
           FROM "{}" c WHERE c.processor = {processor} FOR UPDATE OF c SKIP LOCKED"#,
        tables.parked, tables.checkpoints
    );
    lock
}

/// Builds the read of `processor`'s checkpoint that locks it, waiting for another worker's
/// batch to end.
fn hold(tables: &ContextTables, processor: &ProcessorName) -> Statement {
    let mut hold = Statement::default();
    let processor = hold.text(processor.as_str());
    hold.sql = format!(
        r#"SELECT position FROM "{}" WHERE processor = {processor} FOR UPDATE"#,
        tables.checkpoints
    );
    hold
}

/// Builds the insert of `processor`'s checkpoint at the first event, unless it exists.
fn start(tables: &ContextTables, processor: &ProcessorName) -> Statement {
    let mut start = Statement::default();
    let processor = start.text(processor.as_str());
    start.sql = format!(
        r#"INSERT INTO "{}" (processor, position) VALUES ({processor}, 0) ON CONFLICT (processor) DO NOTHING"#,
        tables.checkpoints
    );
    start
}

/// Builds the update that moves `processor`'s checkpoint to `to`.
fn advance(tables: &ContextTables, processor: &ProcessorName, to: Position) -> Statement {
    let mut advance = Statement::default();
    let to = advance.integer(bigint(to.value()));
    let processor = advance.text(processor.as_str());
    advance.sql = format!(
        r#"UPDATE "{}" SET position = {to} WHERE processor = {processor}"#,
        tables.checkpoints
    );
    advance
}

/// Returns a stored checkpoint as a position.
///
/// # Errors
///
/// Returns [`Error::Internal`] if it is negative, which the table's check refuses.
fn position(value: i64) -> Result<Position> {
    u64::try_from(value)
        .map(Position::new)
        .map_err(|error| Error::Internal(format!("a stored checkpoint is negative: {error}")))
}
