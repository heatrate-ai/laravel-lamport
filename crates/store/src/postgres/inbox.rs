//! The inbox of durable commands: submitting, once per idempotency key, and claiming under a
//! lease.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::time::Duration;

use lamport_core::{Claimed, CommandId, CommandName, CommandStatus, Error, NewCommand, Payload, Result, Submitted};

use super::ContextTables;
use super::statement::{Statement, connection, storage};

/// Submits `command` to the inbox in `tables`, once per idempotency key.
///
/// The insert skips a key the inbox holds; a later statement then reads the row that holds it,
/// since under `READ COMMITTED` a statement does not see a row a concurrent submission committed
/// after the statement began, as the insert's skip may have waited for.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the key was submitted before for another command (another name
/// or payload), and [`Error::Storage`] if the database fails.
pub(crate) async fn submit(tables: &ContextTables, command: &NewCommand) -> Result<Submitted> {
    let connection = connection(tables)?;
    let inserted = insert(tables, command)
        .on(&connection)
        .select_one_as::<(i64,)>()
        .await
        .map_err(storage)?;
    if let Some((id,)) = inserted {
        return Ok(Submitted {
            id: CommandId::new(id),
            status: CommandStatus::Pending,
            deduplicated: false,
        });
    }
    let Some((id, status, same)) = earlier(tables, command)
        .on(&connection)
        .select_one_as::<(i64, String, bool)>()
        .await
        .map_err(storage)?
    else {
        lamport_core::internal!(
            "the inbox skipped the key {} but holds no command under it",
            command.key
        );
    };
    if !same {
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

/// Builds the insert of `command` as pending, available now, unless its key is taken.
fn insert(tables: &ContextTables, command: &NewCommand) -> Statement {
    let mut insert = Statement::default();
    let key = insert.text(command.key.as_str());
    let name = insert.text(command.name.as_str());
    let payload = insert.text(command.payload.as_json());
    let now = insert.timestamp(laravel::now());
    insert.sql = format!(
        r#"INSERT INTO "{}" (idempotency_key, name, payload, status, attempts, available_at, created_at, updated_at)
           VALUES ({key}, {name}, {payload}::json, 'pending', 0, {now}, {now}, {now})
           ON CONFLICT (idempotency_key) DO NOTHING
           RETURNING id"#,
        tables.commands
    );
    insert
}

/// Builds the read of the command under `command`'s key: its id, its status, and whether it is
/// the same command (name and payload, as written).
fn earlier(tables: &ContextTables, command: &NewCommand) -> Statement {
    let mut earlier = Statement::default();
    let key = earlier.text(command.key.as_str());
    let name = earlier.text(command.name.as_str());
    let payload = earlier.text(command.payload.as_json());
    earlier.sql = format!(
        r#"SELECT id, status, name = {name} AND payload::text = {payload}
           FROM "{}" WHERE idempotency_key = {key}"#,
        tables.commands
    );
    earlier
}

/// Claims the oldest available pending command in `tables` for one attempt, under `lease`.
///
/// One statement, committed at once: it locks the command with `SKIP LOCKED`, so workers
/// claiming at once each take another, counts the attempt, and holds the command until the lease
/// ends. A later statement that completes the attempt is fenced on `(id, attempts)`.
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
        r#"UPDATE "{commands}" SET attempts = attempts + 1, locked_until = {until}, updated_at = {now}
           WHERE id = (
               SELECT id FROM "{commands}"
               WHERE status = 'pending' AND available_at <= {now}
                 AND (locked_until IS NULL OR locked_until <= {now})
               ORDER BY available_at, id
               LIMIT 1
               FOR UPDATE SKIP LOCKED
           )
           RETURNING id, name, payload::text, attempts"#,
        commands = tables.commands
    );
    let claimed = claim
        .on(&connection(tables)?)
        .select_one_as::<(i64, String, String, i32)>()
        .await
        .map_err(storage)?;
    let Some((id, name, payload, attempts)) = claimed else {
        return Ok(None);
    };
    let attempts = u32::try_from(attempts)
        .map_err(|error| lamport_core::internal_err!("the command {id} has {attempts} attempts: {error}"))?;
    Ok(Some(Claimed {
        id: CommandId::new(id),
        name: CommandName::new(name)?,
        payload: Payload::from_json(payload)?,
        attempts,
    }))
}
