//! Pruning append receipts, finished durable commands, and snapshots.

use lamport_core::Result;
use laravel::time::ZonedDateTime;

use super::statement::{Statement, connection, storage};
use super::tables::ContextTables;

/// Removes a context's append receipts written before `before`, and returns how many.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
// ponytail: one DELETE per context; batch it by `written_at` ranges if a window's receipts grow
// past what one statement should lock.
pub(crate) async fn prune_receipts(tables: &ContextTables, before: ZonedDateTime) -> Result<u64> {
    let mut statement = Statement::default();
    let before = statement.timestamp(before);
    statement.sql = format!(
        r#"DELETE FROM "{}" WHERE written_at < {before}"#,
        tables.append_receipts
    );
    let result = statement.on(&connection(tables)?).statement().await.map_err(storage)?;
    Ok(result.rows_affected())
}

/// Removes a context's durable commands that were done or rejected before `before`, and returns
/// how many.
///
/// Personal data kept beside the commands goes in the same statement. Kept on another
/// connection, it loses its reference here, and pruning personal data removes it.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails, and
/// [`lamport_core::Error::Internal`] if it counts no rows.
// ponytail: one DELETE per context; batch it by `updated_at` ranges if a window's commands grow
// past what one statement should lock.
pub(crate) async fn prune_commands(tables: &ContextTables, before: ZonedDateTime) -> Result<u64> {
    let mut statement = Statement::default();
    let before = statement.timestamp(before);
    let personal = match tables.personal_apart() {
        Some(_) => String::new(),
        None => format!(
            r#", personal AS (DELETE FROM "{}" WHERE reference IN (SELECT reference FROM gone))"#,
            tables.personal
        ),
    };
    // The index on `updated_at` holds only the finished commands, under the same condition.
    statement.sql = format!(
        r#"WITH gone AS (DELETE FROM "{}" WHERE status IN ('done', 'rejected') AND updated_at < {before} RETURNING reference){personal} SELECT count(*) FROM gone"#,
        tables.commands
    );
    let pruned = statement
        .on(&connection(tables)?)
        .use_write_connection()
        .scalar::<i64>()
        .await
        .map_err(storage)?;
    pruned
        .and_then(|pruned| u64::try_from(pruned).ok())
        .ok_or_else(|| lamport_core::internal_err!("pruning commands counted {pruned:?} rows"))
}

/// Removes a context's snapshots last written before `before`, and returns how many.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(crate) async fn prune_snapshots(tables: &ContextTables, before: ZonedDateTime) -> Result<u64> {
    let mut statement = Statement::default();
    let before = statement.timestamp(before);
    statement.sql = format!(r#"DELETE FROM "{}" WHERE written_at < {before}"#, tables.snapshots);
    let result = statement.on(&connection(tables)?).statement().await.map_err(storage)?;
    Ok(result.rows_affected())
}
