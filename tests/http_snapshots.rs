//! Snapshots over HTTP: `Subscribe` keeps snapshots of a course's seats, and decides the same
//! with them, without them, and when they are gone between requests.

use std::time::Duration;

use lamport::{ContextName, Decider, Store};
use laravel::testing::prelude::*;

use crate::http_courses::{define, subscribe};
use crate::support::database_url;
use crate::workbench;
use crate::workbench::commands::Subscribe;

/// Runs each case on both stores, with a snapshot written by every run that folds one event or
/// more (`from_snapshots`) and with none written (`without_snapshots`).
macro_rules! on_both_stores {
    ($($case:ident),* $(,)?) => {
        mod memory {
            $(
                #[laravel::test(app = super::snapshotting_in_memory)]
                async fn $case(app: laravel::Application) {
                    super::$case(app).await;
                }
            )*
        }

        mod slow {
            mod postgres {
                $(
                    #[laravel::test(app = super::super::snapshotting_on_postgres)]
                    async fn $case(app: laravel::Application) {
                        super::super::$case(app).await;
                    }
                )*
            }
        }
    };
}

on_both_stores!(
    subscribing_from_snapshots_decides_as_without_them,
    subscribing_decides_the_same_when_the_snapshots_are_gone_between_requests,
);

mod without_snapshots {
    mod memory {
        #[laravel::test(app = super::super::unsnapshotted_in_memory)]
        async fn subscribing_without_snapshots_decides_as_from_them(app: laravel::Application) {
            super::super::students_subscribe_until_the_course_is_full(&app, async || {}).await;
            assert!(!super::super::kept(&app).await);
        }
    }

    mod slow {
        #[laravel::test(app = super::super::unsnapshotted_on_postgres)]
        async fn subscribing_without_snapshots_decides_as_from_them(app: laravel::Application) {
            super::super::students_subscribe_until_the_course_is_full(&app, async || {}).await;
            assert!(!super::super::kept(&app).await);
        }
    }
}

/// Returns the workbench keeping its events in memory, writing a snapshot once a run folds
/// `every` events.
fn in_memory(every: u32) -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_env("LAMPORT_SNAPSHOT_EVERY", every.to_string())
        .create()
}

/// Returns the workbench keeping its events in `PostgreSQL`, writing a snapshot once a run
/// folds `every` events.
fn on_postgres(every: u32) -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "postgres")
        .with_env("LAMPORT_SNAPSHOT_EVERY", every.to_string())
        .with_env("DATABASE_URL", database_url("lamport_workbench_test"))
        .refresh_database()
        .create()
}

/// Returns the workbench in memory, writing a snapshot whenever a run folds an event.
fn snapshotting_in_memory() -> Application {
    in_memory(1)
}

/// Returns the workbench on `PostgreSQL`, writing a snapshot whenever a run folds an event.
fn snapshotting_on_postgres() -> Application {
    on_postgres(1)
}

/// Returns the workbench in memory, folding too few events to write a snapshot.
fn unsnapshotted_in_memory() -> Application {
    in_memory(1000)
}

/// Returns the workbench on `PostgreSQL`, folding too few events to write a snapshot.
fn unsnapshotted_on_postgres() -> Application {
    on_postgres(1000)
}

/// Returns whether `Subscribe` keeps a snapshot of the course `rust-101`.
async fn kept(app: &Application) -> bool {
    let context = ContextName::default();
    let command = Subscribe {
        course: "rust-101".to_owned(),
        student: String::new(),
        email: String::new().into(),
    };
    let Some(snapshots) = Subscribe::snapshots() else {
        return false;
    };
    let criteria = command.criteria().unwrap();
    let key = snapshots.key(&context, Subscribe::NAME, &criteria);
    let store = app.resolve::<Store>().await;
    let read = store.read_from_snapshot(&context, &criteria, &key, None).await.unwrap();
    read.snapshot.is_some()
}

/// Removes every snapshot the application keeps.
async fn forget(app: &Application) {
    app.travel(1.second());
    app.resolve::<Store>()
        .await
        .prune_snapshots(Duration::ZERO)
        .await
        .unwrap();
}

/// Defines a course of three seats, and subscribes students until it is full, calling `between`
/// after each request.
async fn students_subscribe_until_the_course_is_full(app: &Application, between: impl AsyncFn()) {
    define(app, "rust-101", 3).await.assert_created();
    between().await;
    for student in ["ada", "grace", "linus"] {
        subscribe(app, "rust-101", student)
            .await
            .assert_created()
            .assert_json(json!({ "course": "rust-101", "student": student }));
        between().await;
    }

    subscribe(app, "rust-101", "ada")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "ada is already subscribed to rust-101" }));
    between().await;
    subscribe(app, "rust-101", "barbara")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "the course rust-101 is full" }));
}

async fn subscribing_from_snapshots_decides_as_without_them(app: Application) {
    students_subscribe_until_the_course_is_full(&app, async || {}).await;
    assert!(kept(&app).await, "each run kept a snapshot of the course");
}

async fn subscribing_decides_the_same_when_the_snapshots_are_gone_between_requests(app: Application) {
    students_subscribe_until_the_course_is_full(&app, async || forget(&app).await).await;
    assert!(kept(&app).await, "the last run kept a snapshot of the course");
}
