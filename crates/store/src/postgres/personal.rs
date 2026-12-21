//! Personal data kept on a connection apart from the events: written before the append that
//! refers to it, fetched in one query per read, and pruned once no event refers to it.

use std::collections::{HashMap, HashSet};

use lamport_core::{PersonalEntry, Result};
use laravel::db::Connection;
use laravel::time::ZonedDateTime;

use super::read::PersonalRow;
use super::statement::{Statement, connection, storage};
use super::tables::ContextTables;

/// How many references one round of pruning looks up.
const PRUNE_BATCH: i64 = 1_000;

/// Returns a new reference for `personal`, an event's or a command's personal data, if it has
/// any.
///
/// A reference is a `UUIDv7`, ordered by time, so the personal table's key grows at its end.
pub(super) fn reference(personal: &[PersonalEntry]) -> Option<String> {
    // Panics only if the operating system gives no random bytes, as Laravel's sessions do.
    (!personal.is_empty()).then(|| laravel::str::uuid7().to_string())
}

/// Returns whether `stored`, personal data as a read returns it, is `entries`, where an erased
/// subject's matches whatever its entry holds.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Internal`] if `stored` does not decode.
pub(super) fn same_personal(stored: Option<&str>, entries: &[PersonalEntry]) -> Result<bool> {
    let rows = PersonalRow::parse(stored)?;
    Ok(rows.len() == entries.len()
        && entries.iter().all(|entry| {
            rows.iter().any(|row| {
                row.key == entry.subject.key.as_str()
                    && row.value == entry.subject.value.as_str()
                    && row
                        .fields
                        .as_ref()
                        .is_none_or(|fields| fields.get() == entry.fields.as_json())
            })
        }))
}

/// Binds `entry` of the event under `reference`, a placeholder, and returns its row of the
/// personal table, written at `at`, a placeholder.
pub(super) fn row(statement: &mut Statement, reference: &str, entry: &PersonalEntry, at: &str) -> String {
    let (key, value) = (
        statement.text(entry.subject.key.as_str()),
        statement.text(entry.subject.value.as_str()),
    );
    let fields = statement.text(entry.fields.as_json());
    format!("({reference}, {key}, {value}, {fields}::json, {at})")
}

/// Returns the columns [`row`] fills, in its order.
pub(super) const COLUMNS: &str = "(reference, subject_key, subject_value, fields, written_at)";

/// Writes and commits each of `data`, personal data under its reference, on the personal data's
/// own connection, before the append or submission that refers to it.
///
/// One that then fails leaves data nothing refers to, which [`prune_personal`] removes.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(super) async fn write_apart<'a>(
    tables: &ContextTables,
    data: impl Iterator<Item = (&'a String, &'a [PersonalEntry])>,
    now: ZonedDateTime,
) -> Result<()> {
    let Some(name) = tables.personal_apart() else {
        return Ok(());
    };
    let mut statement = Statement::default();
    let at = statement.timestamp(now);
    let mut rows = Vec::new();
    for (reference, personal) in data {
        let reference = format!("{}::uuid", statement.text(reference.as_str()));
        rows.extend(personal.iter().map(|entry| row(&mut statement, &reference, entry, &at)));
    }
    if rows.is_empty() {
        return Ok(());
    }
    statement.sql = format!(
        r#"INSERT INTO "{}" {COLUMNS} VALUES {}"#,
        tables.personal,
        rows.join(", ")
    );
    statement
        .on(&laravel::db::connection(name).map_err(storage)?)
        .statement()
        .await
        .map_err(storage)?;
    Ok(())
}

/// Replaces each reference in `slots`, as [`personal_of`](super::read::personal_of) selects it
/// when the personal data is on another connection, with that data, fetched in one query.
///
/// A reference whose data is gone becomes `None`, as it does when the data is beside the events.
/// Without a connection of its own, the slots already hold the data, and nothing changes.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(super) async fn fetch_apart<'a>(
    tables: &ContextTables,
    slots: impl Iterator<Item = &'a mut Option<String>>,
) -> Result<()> {
    let Some(name) = tables.personal_apart() else {
        return Ok(());
    };
    let slots: Vec<&mut Option<String>> = slots.filter(|slot| slot.is_some()).collect();
    if slots.is_empty() {
        return Ok(());
    }
    let mut statement = Statement::default();
    let references = statement.text(array(slots.iter().filter_map(|slot| slot.as_deref())));
    statement.sql = format!(
        r#"SELECT p.reference::text, json_agg(json_build_array(p.subject_key, p.subject_value, p.fields))::text FROM "{}" p WHERE p.reference = ANY({references}::uuid[]) GROUP BY p.reference"#,
        tables.personal
    );
    let mut found: HashMap<String, String> = statement
        .on(&laravel::db::connection(name).map_err(storage)?)
        // A replica can lack data its event was already read with, which would pass for lost data.
        .use_write_connection()
        .select_as::<(String, String)>()
        .await
        .map_err(storage)?
        .into_iter()
        .collect();
    for slot in slots {
        *slot = slot.take().and_then(|reference| found.remove(&reference));
    }
    Ok(())
}

/// Returns the key of a subject whose personal data under `reference` was erased, if there is one,
/// from the personal data's own connection.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(super) async fn erased_apart(tables: &ContextTables, reference: &str) -> Result<Option<String>> {
    let Some(name) = tables.personal_apart() else {
        return Ok(None);
    };
    let mut statement = Statement::default();
    let reference = format!("{}::uuid", statement.text(reference));
    statement.sql = erased_subject(tables, &reference);
    statement
        .on(&laravel::db::connection(name).map_err(storage)?)
        .use_write_connection()
        .scalar::<String>()
        .await
        .map_err(storage)
}

/// Returns the query of the key of a subject whose personal data under `reference`, a placeholder
/// or a column, was erased.
pub(super) fn erased_subject(tables: &ContextTables, reference: &str) -> String {
    format!(
        r#"SELECT p.subject_key FROM "{}" p WHERE p.reference = {reference} AND p.fields IS NULL ORDER BY p.subject_key LIMIT 1"#,
        tables.personal
    )
}

/// Removes a context's personal data written before `before` that no event refers to, and
/// returns how many rows, one per event and subject.
///
/// Only personal data kept on another connection can lose its event: beside the events, it
/// commits or rolls back with them.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
// ponytail: every prune walks all personal data older than `before`, a thousand references a
// round trip to each database, so a daily prune of ten million rows takes ten thousand rounds.
// Remember the newest reference a prune checked, and start the next from an hour before it, if
// that gets slow.
pub(crate) async fn prune_personal(tables: &ContextTables, before: ZonedDateTime) -> Result<u64> {
    let Some(name) = tables.personal_apart() else {
        return Ok(0);
    };
    let (personal, events) = (laravel::db::connection(name).map_err(storage)?, connection(tables)?);
    // A UUIDv7 is never the nil UUID, so every reference is past it.
    let mut after = "00000000-0000-0000-0000-000000000000".to_owned();
    let mut pruned = 0;
    loop {
        let batch = written_before(tables, &personal, &before, &after).await?;
        let Some(last) = batch.last() else { break };
        after.clone_from(last);
        let referred = referred(tables, &events, &batch).await?;
        let unreferred: Vec<&String> = batch
            .iter()
            .filter(|reference| !referred.contains(*reference))
            .collect();
        if !unreferred.is_empty() {
            let mut delete = Statement::default();
            let references = delete.text(array(unreferred.iter().map(|reference| reference.as_str())));
            delete.sql = format!(
                r#"DELETE FROM "{}" WHERE reference = ANY({references}::uuid[])"#,
                tables.personal
            );
            pruned += delete.on(&personal).statement().await.map_err(storage)?.rows_affected();
        }
        if i64::try_from(batch.len()).unwrap_or(i64::MAX) < PRUNE_BATCH {
            break;
        }
    }
    Ok(pruned)
}

/// Returns the next references, in order, past `after` whose personal data was written before
/// `before`.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
async fn written_before(
    tables: &ContextTables,
    personal: &Connection,
    before: &ZonedDateTime,
    after: &str,
) -> Result<Vec<String>> {
    let mut statement = Statement::default();
    let (before, after, limit) = (
        statement.timestamp(before.clone()),
        statement.text(after),
        statement.integer(PRUNE_BATCH),
    );
    statement.sql = format!(
        r#"SELECT reference::text FROM "{}" WHERE reference > {after}::uuid AND written_at < {before} GROUP BY reference ORDER BY reference LIMIT {limit}"#,
        tables.personal
    );
    Ok(statement
        .on(personal)
        .select_as::<(String,)>()
        .await
        .map_err(storage)?
        .into_iter()
        .map(|(reference,)| reference)
        .collect())
}

/// Returns which of `references` an event or a command refers to.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
async fn referred(tables: &ContextTables, events: &Connection, references: &[String]) -> Result<HashSet<String>> {
    let mut statement = Statement::default();
    let list = statement.text(array(references.iter().map(String::as_str)));
    statement.sql = format!(
        r#"SELECT reference::text FROM "{events}" WHERE reference = ANY({list}::uuid[])
           UNION SELECT reference::text FROM "{commands}" WHERE reference = ANY({list}::uuid[])"#,
        events = tables.events,
        commands = tables.commands,
    );
    Ok(statement
        .on(events)
        .select_as::<(String,)>()
        .await
        .map_err(storage)?
        .into_iter()
        .map(|(reference,)| reference)
        .collect())
}

/// Returns `references` as a PostgreSQL array literal, which UUIDs need no quoting in.
fn array<'a>(references: impl Iterator<Item = &'a str>) -> String {
    format!("{{{}}}", references.collect::<Vec<_>>().join(","))
}
