//! The database that commits, for tests where appenders meet on connections of their own (D22).

use lamport::ContextTables;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, AssertSqlSafe, DatabaseManager};
use laravel::testing::prelude::*;

use super::database_url;

/// The connection to the database that commits.
pub const COMMITTED: &str = "committed";

/// Creates the `lamport_commit` database if it is missing, and names it [`COMMITTED`].
pub async fn committed_database(app: &Application) {
    let exists = db::query!("SELECT count(*) FROM pg_database WHERE datname = 'lamport_commit'")
        .scalar::<i64>()
        .await
        .unwrap();
    if exists == Some(0) {
        // Another test process may create it first.
        if let Err(error) = db::query!("CREATE DATABASE lamport_commit").statement().await {
            assert!(error.to_string().contains("already exists"), "{error}");
        }
    }
    app.resolve::<DatabaseManager>()
        .await
        .add_connection(COMMITTED, ConnectionConfig::new(database_url("lamport_commit")));
}

/// Drops `tables` if they exist.
pub async fn drop_tables(tables: &ContextTables) {
    let names: Vec<String> = [&tables.events, &tables.tags, &tables.append_receipts, &tables.head]
        .iter()
        .map(|table| format!(r#""{table}""#))
        .collect();
    db::connection(COMMITTED)
        .unwrap()
        .query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {}", names.join(", "))))
        .statement()
        .await
        .unwrap();
}
