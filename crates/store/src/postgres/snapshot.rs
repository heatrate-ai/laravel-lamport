//! Snapshots: read with the events after them in one statement, and written by upsert.

use lamport_core::{
    Criterion, Error, Event, EventName, FromSnapshot, NewSnapshot, PersonalDataErased, Position, Result, SnapshotKey,
    StoredSnapshot,
};
use laravel::db::FromRow;
use laravel::time::Timestamp;

use super::append::{HeadLock, lock_head};
use super::personal::fetch_apart;
use super::read::{Row, check_personal_tags, named, personal_of, selected, selection};
use super::statement::{Statement, bigint, connection, storage};
use super::tables::ContextTables;

/// A row of a read from a snapshot: the snapshot's columns, `None` without one, then a read's.
#[derive(Debug, Clone, Default, FromRow)]
struct SnapshotRow {
    snapshot_head: Option<i64>,
    snapshot_state: Option<String>,
    head: i64,
    position: Option<i64>,
    name: Option<String>,
    payload: Option<String>,
    tags: Option<String>,
    actor: Option<String>,
    correlation: Option<String>,
    causation: Option<String>,
    causation_id: Option<i64>,
    trace: Option<String>,
    recorded_at: Option<Timestamp>,
    personal: Option<String>,
}

impl SnapshotRow {
    /// Returns the snapshot's columns and the read's row.
    fn split(self) -> (Option<(i64, String)>, Row) {
        let snapshot = self.snapshot_head.zip(self.snapshot_state);
        let row = Row {
            head: self.head,
            position: self.position,
            name: self.name,
            payload: self.payload,
            tags: self.tags,
            actor: self.actor,
            correlation: self.correlation,
            causation: self.causation,
            causation_id: self.causation_id,
            trace: self.trace,
            recorded_at: self.recorded_at,
            personal: self.personal,
        };
        (snapshot, row)
    }
}

/// Reads the snapshot `key` of a context with the events `criteria` select from its head on, at
/// most `limit` of them.
///
/// The head row is joined to the snapshot, which counts only if its head is not past the
/// context's, and both to the events from the snapshot's head on, or from the first position
/// without one: all three come from one statement, so they agree.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if a stored row
/// does not decode.
pub(crate) async fn read_from_snapshot(
    tables: &ContextTables,
    criteria: &[Criterion],
    key: &SnapshotKey,
    limit: Option<usize>,
) -> Result<FromSnapshot> {
    check_personal_tags(tables, named(criteria))?;
    let mut read = Statement::default();
    let key = read.text(key.to_string());
    let limit = limit.map(|limit| read.integer(bigint(u64::try_from(limit).unwrap_or(u64::MAX))));
    let inner = selected(&mut read, tables, criteria, "COALESCE(s.head, 0)", limit.as_deref());
    read.sql = format!(
        r#"SELECT s.head AS snapshot_head, s.state::text AS snapshot_state, h.next_position AS head, e.position, e.name, e.payload::text, e.tags::text, e.actor, e.correlation, e.causation, e.causation_id, e.trace, e.recorded_at, {personal} FROM "{head}" h LEFT JOIN "{snapshots}" s ON s.key = decode({key}, 'hex') AND s.head <= h.next_position LEFT JOIN LATERAL ({inner}) e ON true ORDER BY e.position"#,
        head = tables.head,
        snapshots = tables.snapshots,
        personal = personal_of(tables, "e"),
    );
    let mut rows = read
        .on(&connection(tables)?)
        .select_as::<SnapshotRow>()
        .await
        .map_err(storage)?;
    fetch_apart(tables, rows.iter_mut().map(|row| &mut row.personal)).await?;
    let mut snapshot = None;
    let rows = rows
        .into_iter()
        .map(|row| {
            let (kept, row) = row.split();
            snapshot = snapshot.take().or(kept);
            row
        })
        .collect();
    let selection = selection(rows)?;
    let snapshot = snapshot
        .map(|(head, state)| {
            let head = u64::try_from(head)
                .map_err(|error| Error::Internal(format!("a snapshot's head is negative: {error}")))?;
            Ok::<_, Error>(StoredSnapshot {
                head: Position::new(head),
                state,
            })
        })
        .transpose()?;
    Ok(FromSnapshot { snapshot, selection })
}

/// Keeps `snapshot` in a context, at `now`, replacing the one under its key unless that one's
/// head is past this one's.
///
/// Nothing is written if personal data was erased at or after the snapshot's head: its state was
/// read before that, so it can hold the data. The head's lock keeps an erase from committing
/// between this check and the write.
///
/// The write is a transaction of its own, or a savepoint in one already open on the context's
/// connection, so a failed write leaves that transaction usable.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if the head's row is
/// missing, or if the criteria do not serialize, which names and tags always do.
pub(crate) async fn write_snapshot(
    tables: &ContextTables,
    snapshot: &NewSnapshot,
    now: laravel::time::ZonedDateTime,
) -> Result<()> {
    let mut write = Statement::default();
    let values = [
        format!("decode({}, 'hex')", write.text(snapshot.key.to_string())),
        write.text(snapshot.command.as_str()),
        write.integer(i64::from(snapshot.version)),
        format!("{}::jsonb", write.text(criteria_json(&snapshot.criteria)?)),
        write.integer(bigint(snapshot.head.value())),
        format!("{}::json", write.text(snapshot.state.as_str())),
        write.timestamp(now),
    ]
    .join(", ");
    let (erased, head) = (
        write.text(PersonalDataErased::NAME),
        write.integer(bigint(snapshot.head.value())),
    );
    write.sql = format!(
        r#"INSERT INTO "{snapshots}" AS s (key, command, version, criteria, head, state, written_at) SELECT {values} WHERE NOT EXISTS (SELECT 1 FROM "{events}" e WHERE e.name = {erased} AND e.position >= {head}) ON CONFLICT (key) DO UPDATE SET command = EXCLUDED.command, version = EXCLUDED.version, criteria = EXCLUDED.criteria, head = EXCLUDED.head, state = EXCLUDED.state, written_at = EXCLUDED.written_at WHERE s.head <= EXCLUDED.head"#,
        snapshots = tables.snapshots,
        events = tables.events,
    );
    // A transaction of its own: inside a durable command's attempt that makes it a savepoint,
    // so a write that fails never aborts the attempt's transaction.
    connection(tables)?
        .transaction(async move |tx| {
            lock_head(tx, tables, HeadLock::Snapshot).await?;
            write.within(tx).statement().await?;
            Ok(())
        })
        .await
        .map_err(|error| error.downcast_ref::<Error>().cloned().unwrap_or_else(|| storage(error)))
}

/// Returns criteria as a snapshot keeps them: `[{"names": [..], "tags": [[key, value], ..]}, ..]`,
/// tags as the events table keeps them, but a personal tag without its value: `[key, null]`.
///
/// # Errors
///
/// Returns [`Error::Internal`] if they do not serialize, which strings always do.
fn criteria_json(criteria: &[Criterion]) -> Result<String> {
    let criteria: Vec<serde_json::Value> = criteria
        .iter()
        .map(|criterion| {
            let names: Vec<&str> = criterion.names.iter().map(EventName::as_str).collect();
            let tags: Vec<[Option<&str>; 2]> = criterion
                .tags
                .iter()
                .map(|tag| {
                    [
                        Some(tag.key.as_str()),
                        (!tag.is_personal()).then_some(tag.value.as_str()),
                    ]
                })
                .collect();
            serde_json::json!({ "names": names, "tags": tags })
        })
        .collect();
    serde_json::to_string(&criteria).map_err(|error| Error::Internal(format!("criteria do not serialize: {error}")))
}
