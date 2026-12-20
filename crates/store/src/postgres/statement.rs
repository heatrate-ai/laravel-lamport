//! SQL built at run time, with every value bound and cast.

use lamport_core::{Error, Result};
use std::fmt::Write as _;

use laravel::db::{AssertSqlSafe, Connection, DatabaseError, Query, QueryError, Transaction};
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

    /// Binds `value` as [`text`](Self::text) does, or returns a null of type `text` for `None`.
    pub(crate) fn optional_text(&mut self, value: Option<&str>) -> String {
        value.map_or_else(|| "NULL::text".to_owned(), |value| self.text(value))
    }

    /// Returns the condition that `column` holds `value`, or is null for `None`.
    ///
    /// Unlike `IS NOT DISTINCT FROM`, both forms can use an index.
    pub(crate) fn is(&mut self, column: &str, value: Option<&str>) -> String {
        value.map_or_else(
            || format!("{column} IS NULL"),
            |value| format!("{column} = {}", self.text(value)),
        )
    }

    /// Binds `value` and returns its placeholder, cast to `bigint`.
    pub(crate) fn integer(&mut self, value: i64) -> String {
        self.binds.push(Bind::Integer(value));
        format!("${}::bigint", self.binds.len())
    }

    /// Binds `value` as [`integer`](Self::integer) does, or returns a null of type `bigint` for
    /// `None`.
    pub(crate) fn optional_integer(&mut self, value: Option<i64>) -> String {
        value.map_or_else(|| "NULL::bigint".to_owned(), |value| self.integer(value))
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

/// Returns a database error as the store reports it: the server's code and the query, never
/// the server's message, which can quote a bound value such as a payload.
#[expect(clippy::needless_pass_by_value, reason = "used as `map_err(storage)`")]
pub(crate) fn storage(error: laravel::Error) -> Error {
    let Some(database) = error.downcast_ref::<DatabaseError>() else {
        // Not from the database: a connection that is not configured, for example.
        return Error::Storage(error.to_string());
    };
    let mut message = match database.as_server_error() {
        // An append that waits for another under REPEATABLE READ or SERIALIZABLE fails here.
        Some(server) if server.code.as_deref() == Some("40001") => format!(
            "SQLSTATE 40001 ({:?}; the PostgreSQL engine needs READ COMMITTED, PostgreSQL's default \
             isolation level)",
            server.kind
        ),
        Some(server) => format!(
            "SQLSTATE {} ({:?})",
            server.code.as_deref().unwrap_or("unknown"),
            server.kind
        ),
        None => database.to_string(),
    };
    if let Some(failed) = error.downcast_ref::<QueryError>() {
        let _ = write!(
            message,
            " (Connection: {}, SQL: {})",
            failed.query.connection, failed.query.sql
        );
    }
    Error::Storage(message)
}

/// Returns `value` as a Postgres `bigint`. Positions and limits past `i64::MAX` cannot exist
/// in a table, so they read as the largest.
pub(crate) fn bigint(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
