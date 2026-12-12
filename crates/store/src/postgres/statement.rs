//! SQL built at run time, with every value bound and cast.

use lamport_core::{Error, Result};
use laravel::db::{AssertSqlSafe, Connection, Query, Transaction};
use laravel::time::ZonedDateTime;

use super::tables::ContextTables;

/// A value bound to a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bind {
    Text(String),
    Integer(i64),
    Timestamp(ZonedDateTime),
}

/// SQL text with its bound values. The text holds checked table names and placeholders only.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Statement {
    pub(crate) sql: String,
    pub(crate) binds: Vec<Bind>,
}

impl Statement {
    /// Binds `value` and returns its placeholder, cast to `text`: Postgres leaves bound strings
    /// untyped.
    pub(crate) fn text(&mut self, value: impl Into<String>) -> String {
        self.binds.push(Bind::Text(value.into()));
        format!("${}::text", self.binds.len())
    }

    /// Binds `value` and returns its placeholder, cast to `bigint`.
    pub(crate) fn integer(&mut self, value: i64) -> String {
        self.binds.push(Bind::Integer(value));
        format!("${}::bigint", self.binds.len())
    }

    /// Returns the statement as a query on `connection`, with its values bound.
    pub(crate) fn on(self, connection: &Connection) -> Query<'static> {
        bind(connection.query(AssertSqlSafe(self.sql)), self.binds)
    }

    /// Binds `value` and returns its placeholder, cast to `timestamptz`.
    pub(crate) fn timestamp(&mut self, value: ZonedDateTime) -> String {
        self.binds.push(Bind::Timestamp(value));
        format!("${}::timestamptz", self.binds.len())
    }

    /// Returns the statement as a query in `tx`, with its values bound.
    pub(crate) fn within<'tx>(self, tx: &'tx mut Transaction<'_>) -> Query<'tx> {
        bind(tx.query(AssertSqlSafe(self.sql)), self.binds)
    }
}

/// Binds `binds` to `query`, in order.
fn bind(query: Query<'_>, binds: Vec<Bind>) -> Query<'_> {
    binds.into_iter().fold(query, |query, bind| match bind {
        Bind::Text(value) => query.bind(value),
        Bind::Integer(value) => query.bind(value),
        Bind::Timestamp(value) => query.bind(value),
    })
}

/// Returns the connection a context's tables are on.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the connection is not configured.
pub(crate) fn connection(tables: &ContextTables) -> Result<Connection> {
    match &tables.connection {
        Some(name) => laravel::db::connection(name),
        None => laravel::db::default_connection(),
    }
    .map_err(storage)
}

/// Returns a database error as the store reports it.
#[expect(clippy::needless_pass_by_value, reason = "used as `map_err(storage)`")]
pub(crate) fn storage(error: laravel::Error) -> Error {
    Error::Storage(error.to_string())
}

/// Returns `value` as a Postgres `bigint`. Positions and limits past `i64::MAX` cannot exist
/// in a table, so they read as the largest.
pub(crate) fn bigint(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
