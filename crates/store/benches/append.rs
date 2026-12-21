//! Appends per second on one PostgreSQL context, with and without a condition, on an ordinary tag
//! and on a personal one, and reads of one event by each.
//!
//! Run with `cargo bench -p laravel-lamport-store`. It needs the test server
//! (`LAMPORT_TEST_DATABASE_URL`, by default the one of `compose.yaml`) and appends to context
//! `bench` in database `lamport_bench`, which it creates if missing and whose tables it drops
//! before and after.

#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "a benchmark and its helpers panic on failure by design"
)]

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use lamport_facade::{
    Append, Condition, ContextName, ContextTables, Criterion as Selects, EventName, NewEvent, Payload, PersonalEntry,
    PersonalTag, Position, Store, Tag,
};
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, DatabaseManager};

/// The connection to the benchmark's database.
const BENCH: &str = "bench";

/// Returns the URL of the database `name` on the test server.
fn database_url(name: &str) -> String {
    let server = std::env::var("LAMPORT_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
    let (server, _) = server.rsplit_once('/').expect("the database URL names a database");
    format!("{server}/{name}")
}

/// Creates the `lamport_bench` database if missing, names it [`BENCH`], and gives `tables`
/// fresh tables.
async fn prepare(app: &laravel::Application, tables: &ContextTables) {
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
    app.resolve::<DatabaseManager>()
        .await
        .add_connection(BENCH, ConnectionConfig::new(database_url("lamport_bench")));
    drop_tables(tables).await;
    db::connection(BENCH)
        .expect("the bench connection is registered")
        .transaction(async |tx| lamport_facade::create_context_tables(tx, tables).await)
        .await
        .expect("the tables are created");
}

/// Drops `tables` if they exist.
async fn drop_tables(tables: &ContextTables) {
    db::connection(BENCH)
        .expect("the bench connection is registered")
        .transaction(async |tx| lamport_facade::drop_context_tables(tx, tables).await)
        .await
        .expect("the tables are dropped");
}

/// What an appended event carries, and what its condition is on.
#[derive(Clone, Copy, PartialEq)]
enum Carries {
    /// An ordinary tag, which the condition is on.
    Tag,
    /// Personal data besides, with the condition on the ordinary tag.
    PersonalData,
    /// Personal data with a personal tag, which the condition is on.
    PersonalTag,
}

/// Returns the address of `entity`.
fn address(entity: u64) -> Tag {
    Tag::personal("email", format!("{entity}@example.com")).expect("the tag is valid")
}

/// Returns an append of one event tagged `entity`, guarded by that tag, or by its personal tag,
/// from `marker` if given.
fn append(entity: u64, marker: Option<Position>, carries: Carries) -> Append {
    let subject = Tag::new("entity", entity.to_string()).expect("the tag is valid");
    let personal = PersonalEntry {
        subject: subject.clone(),
        fields: Payload::from_json(format!(r#"{{"email":"{entity}@example.com"}}"#)).expect("the fields are JSON"),
    };
    let personal_tag = PersonalTag {
        tag: address(entity),
        subject: subject.clone(),
    };
    let tag = match carries {
        Carries::PersonalTag => address(entity),
        Carries::Tag | Carries::PersonalData => subject.clone(),
    };
    Append {
        events: vec![NewEvent {
            name: EventName::new("Registered").expect("the name is valid"),
            tags: vec![subject],
            payload: Payload::from_json(r#"{"plan":"pro","seats":5}"#).expect("the payload is JSON"),
            personal: if carries == Carries::Tag {
                Vec::new()
            } else {
                vec![personal]
            },
            personal_tags: if carries == Carries::PersonalTag {
                vec![personal_tag]
            } else {
                Vec::new()
            },
        }],
        condition: marker.map(|marker| Condition {
            marker,
            criteria: vec![Selects {
                names: Vec::new(),
                tags: vec![tag],
            }],
        }),
        ..Append::default()
    }
}

fn appends(c: &mut Criterion) {
    let runtime = tokio::runtime::Runtime::new().expect("the runtime starts");
    let app = laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database_url("postgres"))
        .create();
    let context = ContextName::new(BENCH).expect("the name is valid");
    let tables = ContextTables {
        connection: Some(BENCH.to_owned()),
        ..ContextTables::new(&context).expect("the names are valid")
    };
    runtime.block_on(app.scope(async || prepare(&app, &tables).await));
    let store = Store::postgres([(context.clone(), tables.clone())]).expect("the context is configured");
    // Each append gets an entity of its own, so every conditional append is accepted.
    let entity = AtomicU64::new(0);

    let mut group = c.benchmark_group("append");
    group.throughput(Throughput::Elements(1));
    for (name, guarded, carries) in [
        ("unconditional", false, Carries::Tag),
        ("conditional", true, Carries::Tag),
        ("conditional, personal data", true, Carries::PersonalData),
        ("conditional, personal tag", true, Carries::PersonalTag),
    ] {
        group.bench_function(name, |b| {
            b.iter_custom(|iterations| {
                runtime.block_on(app.scope(async || {
                    let mut head = store
                        .read(&context, &[], Position::ZERO, Some(0))
                        .await
                        .expect("the head reads")
                        .head;
                    let start = Instant::now();
                    for _ in 0..iterations {
                        let next = entity.fetch_add(1, Ordering::Relaxed);
                        let appended = store
                            .append(&context, &append(next, guarded.then_some(head), carries))
                            .await
                            .expect("the append is accepted");
                        head = black_box(appended).next;
                    }
                    start.elapsed()
                }))
            });
        });
    }
    group.finish();

    // An event with a personal tag, found by either of its tags.
    let last = entity.fetch_add(1, Ordering::Relaxed);
    runtime
        .block_on(app.scope(async || store.append(&context, &append(last, None, Carries::PersonalTag)).await))
        .expect("the append is accepted");
    let mut group = c.benchmark_group("lookup");
    for (name, tag) in [
        ("tag", Tag::new("entity", last.to_string()).expect("the tag is valid")),
        ("personal tag", address(last)),
    ] {
        let criteria = [Selects {
            names: Vec::new(),
            tags: vec![tag],
        }];
        group.bench_function(name, |b| {
            b.iter_custom(|iterations| {
                runtime.block_on(app.scope(async || {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        let found = store.read(&context, &criteria, Position::ZERO, None).await;
                        assert_eq!(black_box(found).expect("the event reads").events.len(), 1);
                    }
                    start.elapsed()
                }))
            });
        });
    }
    group.finish();

    runtime.block_on(app.scope(async || drop_tables(&tables).await));
}

criterion_group! {
    name = benches;
    config = Criterion::default().measurement_time(Duration::from_secs(10));
    targets = appends
}
criterion_main!(benches);
