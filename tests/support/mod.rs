//! Helpers shared by the test suites.

pub mod committed;

use lamport::{ContextName, ContextTables, Criterion, EventName, NewEvent, Payload, Store, Tag};

/// Returns an event named `name`, tagged with each `key`=`value` pair, with an empty payload.
pub fn event(name: &str, tags: &[(&str, &str)]) -> NewEvent {
    NewEvent {
        name: EventName::new(name).unwrap(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
        payload: Payload::from_json("{}").unwrap(),
    }
}

/// Returns a criterion selecting events with all the `key`=`value` tags.
pub fn tagged(tags: &[(&str, &str)]) -> Criterion {
    Criterion {
        names: Vec::new(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
    }
}

laravel::db::migrations!(fn migrations = "tests/database/migrations");

/// Returns the test application: the package's migrations on a `PostgreSQL` test database.
///
/// The server is `LAMPORT_TEST_DATABASE_URL`, by default the demo's (`compose.yaml` in
/// `../laravel-lamport-demo`). Each test borrows a copy of the database and never commits.
pub fn configure() -> laravel::foundation::ApplicationBuilder {
    let url = database_url("lamport_test");
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", url)
        .with_migrations(migrations())
        .refresh_database()
}

/// Returns a booted-on-demand test application, for `#[laravel::test(app = support::create)]`.
pub fn create() -> laravel::Application {
    configure().create()
}

/// Returns a test application without a database, for tests of the memory engine.
pub fn bare() -> laravel::Application {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

/// Returns a store on `PostgreSQL` with the contexts the test migrations create: the default
/// context and `billing`.
pub fn postgres() -> Store {
    let billing = ContextName::new("billing").unwrap();
    Store::postgres([
        (
            ContextName::default(),
            ContextTables::new(&ContextName::default()).unwrap(),
        ),
        (billing.clone(), ContextTables::new(&billing).unwrap()),
    ])
    .unwrap()
}

/// Returns the URL of the database `name` on the test server.
pub fn database_url(name: &str) -> String {
    let server = std::env::var("LAMPORT_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
    let (server, _) = server.rsplit_once('/').unwrap();
    format!("{server}/{name}")
}

/// Returns a test application whose default connection is the server's `postgres` database,
/// without `refresh_database`, so that what tests write commits (D22).
pub fn committing() -> laravel::Application {
    committing_config().create()
}

/// Returns the builder of [`committing`], for a test that adds to it.
pub fn committing_config() -> laravel::foundation::ApplicationBuilder {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database_url("postgres"))
}
