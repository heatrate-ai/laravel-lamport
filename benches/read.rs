//! A read of 10,000 events on PostgreSQL, with their personal data kept apart and without.
//!
//! Run with `cargo bench -p laravel-lamport --bench read`. It needs the test server
//! (`LAMPORT_TEST_DATABASE_URL`, by default the one of `compose.yaml`) and runs in context
//! `bench` of database `lamport_bench`, which it creates if missing and whose tables it drops
//! before and after. Both courses hold the same students with the same emails and names: one
//! keeps them in each event's payload, the other as personal data. What is measured is a read
//! of one course's events and their decoding, as a command folding them does.

#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "a benchmark and its helpers panic on failure by design"
)]

use std::hint::black_box;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use lamport::{Append, ContextName, ContextTables, NewEvent, Personal, Position, Store, Tag};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db;

/// The context, and the connection to the benchmark's database.
const BENCH: &str = "bench";

/// How many events each course holds.
const EVENTS: u64 = 10_000;

/// Returns the URL of the database `name` on the test server.
fn database_url(name: &str) -> String {
    let server = std::env::var("LAMPORT_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
    let (server, _) = server.rsplit_once('/').expect("the database URL names a database");
    format!("{server}/{name}")
}

/// A student subscribed, with their email and name in the payload.
#[derive(lamport::Event)]
struct Subscribed {
    #[tag]
    course: String,
    #[tag]
    student: u64,
    email: String,
    name: String,
}

/// A student registered, with their email and name kept as personal data.
#[derive(lamport::Event)]
struct Registered {
    #[tag]
    course: String,
    #[tag]
    student: u64,
    #[personal(subject = "student")]
    email: Personal<String>,
    #[personal(subject = "student")]
    name: Personal<String>,
}

/// Returns an application keeping events on PostgreSQL, in the context `bench`, on the
/// connection `bench` to `lamport_bench`.
fn application() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(lamport::LamportServiceProvider);
        })
        .with_env("DATABASE_URL", database_url("postgres"))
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
        ..ContextTables::new(&context()).expect("the names are valid")
    }
}

fn context() -> ContextName {
    ContextName::new(BENCH).expect("the name is valid")
}

/// Creates the `lamport_bench` database if missing, gives the context fresh tables, and appends
/// both courses' events.
async fn prepare(store: &Store) {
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
    for first in (0..EVENTS).step_by(1_000) {
        let mut events = Vec::new();
        for student in first..first + 1_000 {
            let (email, name) = (format!("student{student}@example.com"), format!("Student {student}"));
            events.push(
                NewEvent::from_event(&Subscribed {
                    course: "inline".to_owned(),
                    student,
                    email: email.clone(),
                    name: name.clone(),
                })
                .expect("the event encodes"),
            );
            events.push(
                NewEvent::from_event(&Registered {
                    course: "personal".to_owned(),
                    student,
                    email: email.into(),
                    name: name.into(),
                })
                .expect("the event encodes"),
            );
        }
        let append = Append {
            events,
            ..Append::default()
        };
        store
            .append(&context(), &append)
            .await
            .expect("the events are appended");
    }
}

/// Drops the context's tables if they exist.
async fn drop_tables() {
    db::connection(BENCH)
        .expect("the bench connection is registered")
        .transaction(async |tx| lamport::drop_context_tables(tx, &tables()).await)
        .await
        .expect("the tables are dropped");
}

/// Reads the course `course` and decodes each of its events as an `E`.
async fn read<E: lamport::Event>(store: &Store, course: &str) {
    let criteria = [lamport::Criterion {
        names: Vec::new(),
        tags: vec![Tag::new("course", course).expect("the tag is valid")],
    }];
    let selection = store
        .read(&context(), &criteria, Position::new(0), None)
        .await
        .expect("the course is read");
    assert_eq!(selection.events.len(), 10_000);
    for event in &selection.events {
        black_box(event.decode::<E>().expect("the event decodes"));
    }
}

fn reads(c: &mut Criterion) {
    let runtime = tokio::runtime::Runtime::new().expect("the runtime starts");
    let app = application();
    let store = runtime.block_on(app.scope(async || {
        let store = app.resolve::<Store>().await;
        prepare(&store).await;
        store
    }));

    let mut group = c.benchmark_group("read_10000");
    group.throughput(Throughput::Elements(EVENTS));
    group.bench_function("inline", |b| {
        b.iter(|| runtime.block_on(app.scope(async || read::<Subscribed>(&store, "inline").await)));
    });
    group.bench_function("personal", |b| {
        b.iter(|| runtime.block_on(app.scope(async || read::<Registered>(&store, "personal").await)));
    });
    group.finish();

    runtime.block_on(app.scope(async || drop_tables().await));
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30).measurement_time(Duration::from_secs(10));
    targets = reads
}
criterion_main!(benches);
