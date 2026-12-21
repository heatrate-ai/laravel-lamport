//! Pruning append receipts and snapshots.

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
