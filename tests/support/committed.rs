//! The database that commits, for tests where appenders meet on connections of their own.

use lamport::ContextTables;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, AssertSqlSafe, DatabaseManager};
use laravel::testing::prelude::*;

use super::database_url;

/// The connection to the database that commits.
pub const COMMITTED: &str = "committed";

/// Returns whether the `lamport_commit` database exists.
async fn exists() -> bool {
    db::query!("SELECT count(*) FROM pg_database WHERE datname = 'lamport_commit'")
        .scalar::<i64>()
        .await
        .unwrap()
        == Some(1)
}

/// Creates the `lamport_commit` database if it is missing, and names it [`COMMITTED`].
pub async fn committed_database(app: &Application) {
    if !exists().await {
        // Another test process may create it first, which `PostgreSQL` reports as a database that
        // exists or as a duplicate key, depending on when the two meet.
        if let Err(error) = db::query!("CREATE DATABASE lamport_commit").statement().await {
            assert!(exists().await, "{error}");
        }
    }
    app.resolve::<DatabaseManager>()
        .await
        .add_connection(COMMITTED, ConnectionConfig::new(database_url("lamport_commit")));
}

/// Drops `tables` if they exist.
pub async fn drop_tables(tables: &ContextTables) {
    db::connection(COMMITTED)
        .unwrap()
        .transaction(async |tx| lamport::drop_context_tables(tx, tables).await)
        .await
        .unwrap();
}

/// Returns once a session waits for a lock on one of `context`'s tables, or `ended` says that the
/// work expected to wait is over.
///
/// It looks on the default connection: inside a transaction, the list of sessions never changes.
pub async fn until_waiting_for_a_lock(context: &str, ended: impl Fn() -> bool) {
    let waiting =
        format!("SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND query LIKE '%{context}%'");
    while !ended() {
        let waiting = db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(waiting.clone()))
            .scalar::<i64>()
            .await
            .unwrap();
        if waiting > Some(0) {
            return;
        }
        tokio::task::yield_now().await;
    }
}
