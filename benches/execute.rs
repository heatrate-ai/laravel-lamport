//! Commands per second through `lamport::execute`, on PostgreSQL and in memory.
//!
//! Run with `cargo bench -p laravel-lamport --bench execute`. It needs the test server
//! (`LAMPORT_TEST_DATABASE_URL`, by default the demo's Postgres on 5433) and runs in context
//! `bench` of database `lamport_bench`, which it creates if missing and whose tables it drops
//! before and after. Each command registers an entity of its own, so it reads no events and is
//! never rejected: what is measured is the executor's read, decide, and conditional append.
//!
//! The memory store scans every event of a context on each read, so each of its samples starts
//! from an empty store: its number is the executor's own cost on a small store.

#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "a benchmark and its helpers panic on failure by design"
)]

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use lamport::{
    Command, ContextName, ContextTables, Criterion as Selects, EventName, Events, LamportServiceProvider, Store,
    StoredEvent, Tag,
};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, AssertSqlSafe};
use serde::{Deserialize, Serialize};

/// The context, and the connection to the benchmark's database.
const BENCH: &str = "bench";

/// Returns the URL of the database `name` on the test server.
fn database_url(name: &str) -> String {
    let server = std::env::var("LAMPORT_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
    let (server, _) = server.rsplit_once('/').expect("the database URL names a database");
    format!("{server}/{name}")
}

/// An entity was registered on a plan.
#[derive(Serialize, Deserialize, lamport::Event)]
struct Registered {
    #[tag]
    entity: u64,
    plan: String,
    seats: u32,
}

/// Registers an entity once.
struct Register {
    entity: u64,
}

impl Command for Register {
    const NAME: &'static str = "Register";
    /// Whether the entity is registered.
    type State = bool;
    type Rejection = &'static str;

    fn criteria(&self) -> lamport::Result<Vec<Selects>> {
        Ok(vec![Selects {
            names: vec![EventName::new(<Registered as lamport::Event>::NAME)?],
            tags: vec![Tag::new("entity", self.entity.to_string())?],
        }])
    }

    fn evolve(&self, _: bool, _: &StoredEvent) -> lamport::Result<bool> {
        Ok(true)
    }

    fn decide(&self, state: &bool) -> Result<Events, &'static str> {
        if *state {
            return Err("the entity is registered");
        }
        Ok(Events::one(&Registered {
            entity: self.entity,
            plan: "pro".to_owned(),
            seats: 5,
        }))
    }
}

/// Returns an application keeping events in `store`, in the context `bench`, on the connection
/// `bench` to `lamport_bench`.
fn application(store: &str) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_env("DATABASE_URL", database_url("postgres"))
        .with_env("LAMPORT_STORE", store)
        .with_env("LAMPORT_CONTEXT", BENCH)
        .with_env("LAMPORT_CONNECTION", BENCH)
        .with_config(|config, _env| {
            config
                .database
                .add_connection(BENCH, ConnectionConfig::new(database_url("lamport_bench")));
        })
        .create()
}

/// Returns the benchmark context's tables, on the connection `bench`.
fn tables() -> ContextTables {
    ContextTables {
        connection: Some(BENCH.to_owned()),
        ..ContextTables::new(&ContextName::new(BENCH).expect("the name is valid")).expect("the names are valid")
    }
}

/// Creates the `lamport_bench` database if missing, and gives the context fresh tables.
async fn prepare() {
    let exists = db::query!("SELECT count(*) FROM pg_database WHERE datname = 'lamport_bench'")
        .scalar::<i64>()
        .await
        .expect("the server answers");
    if exists == Some(0) {
        db::query!("CREATE DATABASE lamport_bench")
            .statement()
            .await
            .expect("the database is created");
    }
    drop_tables().await;
    db::connection(BENCH)
        .expect("the bench connection is registered")
        .transaction(async |tx| lamport::create_context_tables(tx, &tables()).await)
        .await
        .expect("the tables are created");
}

/// Drops the context's tables if they exist.
async fn drop_tables() {
    let tables = tables();
    let names = [&tables.events, &tables.tags, &tables.append_receipts, &tables.head]
        .map(|table| format!(r#""{table}""#))
        .join(", ");
    db::connection(BENCH)
        .expect("the bench connection is registered")
        .query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {names}")))
        .statement()
        .await
        .expect("the tables are dropped");
}

/// How a benchmarked run uses its idempotency key.
#[derive(Clone, Copy)]
enum Key {
    /// No key.
    None,
    /// A key of its own, which leaves a receipt.
    New,
    /// The key of an earlier run, answered from its receipt.
    Repeated,
}

/// Times `iterations` runs of `Register` in `app`, each for an entity of its own, on a fresh
/// memory store if `fresh`.
fn run(
    runtime: &tokio::runtime::Runtime,
    app: &Application,
    entity: &AtomicU64,
    (key, fresh): (Key, bool),
    iterations: u64,
) -> Duration {
    if fresh {
        app.swap(Store::memory());
    }
    runtime.block_on(app.scope(async || {
        if matches!(key, Key::Repeated) {
            lamport::execute(Register { entity: u64::MAX })
                .idempotency_key("repeated")
                .await
                .expect("the first run under the key is accepted");
        }
        let start = Instant::now();
        for _ in 0..iterations {
            let next = entity.fetch_add(1, Ordering::Relaxed);
            let execution = lamport::execute(Register { entity: next });
            let executed = match key {
                Key::None => execution.await,
                Key::New => execution.idempotency_key(format!("run-{next}")).await,
                Key::Repeated => execution.idempotency_key("repeated").await,
            };
            black_box(executed.expect("the command is accepted"));
        }
        start.elapsed()
    }))
}

fn commands(c: &mut Criterion) {
    let runtime = tokio::runtime::Runtime::new().expect("the runtime starts");
    let postgres = application("postgres");
    let memory = application("memory");
    runtime.block_on(postgres.scope(async || prepare().await));
    // Each run gets an entity of its own, so every command decides an event and is accepted.
    let entity = AtomicU64::new(0);

    let mut group = c.benchmark_group("execute");
    group.throughput(Throughput::Elements(1));
    let cases = [
        ("postgres", &postgres, (Key::None, false)),
        ("postgres_new_key", &postgres, (Key::New, false)),
        ("postgres_repeated_key", &postgres, (Key::Repeated, false)),
        ("memory", &memory, (Key::None, true)),
    ];
    for (name, app, how) in cases {
        group.bench_function(name, |b| {
            b.iter_custom(|iterations| run(&runtime, app, &entity, how, iterations));
        });
    }
    group.finish();

    runtime.block_on(postgres.scope(async || drop_tables().await));
}

criterion_group! {
    name = benches;
    config = Criterion::default().measurement_time(Duration::from_secs(10));
    targets = commands
}
criterion_main!(benches);
