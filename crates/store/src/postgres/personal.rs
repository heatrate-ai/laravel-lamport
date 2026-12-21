//! Personal data kept on a connection apart from the events: written before the append that
//! refers to it, fetched in one query per read, and pruned once no event refers to it.

use std::collections::{HashMap, HashSet};

use lamport_core::{Append, PersonalEntry, Result};
use laravel::db::Connection;
use laravel::time::ZonedDateTime;

use super::statement::{Statement, connection, storage};
use super::tables::ContextTables;

/// How many references one round of pruning looks up.
const PRUNE_BATCH: i64 = 1_000;

/// Returns, for each event of `append`, a new reference if it has personal data.
///
/// A reference is a `UUIDv7`, ordered by time, so the personal table's key grows at its end.
pub(super) fn references(append: &Append) -> Vec<Option<String>> {
    append
        .events
        .iter()
        // Panics only if the operating system gives no random bytes, as Laravel's sessions do.
        .map(|event| (!event.personal.is_empty()).then(|| laravel::str::uuid7().to_string()))
        .collect()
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

/// Writes and commits the personal data of `append`'s events under `references`, on the
/// personal data's own connection, before the append.
///
/// An append that then fails leaves data no event refers to, which [`prune_personal`] removes.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(super) async fn write_apart(
    tables: &ContextTables,
    append: &Append,
    references: &[Option<String>],
    now: ZonedDateTime,
) -> Result<()> {
    let Some(name) = tables.personal_apart() else {
        return Ok(());
    };
    let mut statement = Statement::default();
    let at = statement.timestamp(now);
    let mut rows = Vec::new();
    for (event, reference) in append.events.iter().zip(references) {
        let Some(reference) = reference else { continue };
        let reference = format!("{}::uuid", statement.text(reference.as_str()));
        rows.extend(
            event
                .personal
                .iter()
                .map(|entry| row(&mut statement, &reference, entry, &at)),
        );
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

/// Returns which of `references` an event refers to.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
async fn referred(tables: &ContextTables, events: &Connection, references: &[String]) -> Result<HashSet<String>> {
    let mut statement = Statement::default();
    let list = statement.text(array(references.iter().map(String::as_str)));
    statement.sql = format!(
        r#"SELECT reference::text FROM "{}" WHERE reference = ANY({list}::uuid[])"#,
        tables.events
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
