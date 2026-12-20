//! `lamport::testing`: the store fake, `app.lamport_command(..)`, and `concurrently`.

use std::panic::AssertUnwindSafe;

use lamport::testing::{RunsCommands, concurrently, fake};
use lamport::{Actor, Causation, CommandName, CorrelationId, Events, LamportServiceProvider, Metadata};
use laravel::testing::prelude::*;

use crate::courses::{CourseDefined, Refused, StudentSubscribed, defined, subscribe, subscribed};
use crate::execute::{User, in_memory};
use crate::scenario::panic_message;

/// Returns an application configured for `PostgreSQL`, with no database to reach.
fn unreachable_postgres() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .create()
}

/// Returns the message of the panic `check` raises.
fn failure(check: impl FnOnce()) -> String {
    panic_message(AssertUnwindSafe(check))
}

#[tokio::test]
async fn the_fake_swaps_a_memory_store_into_that_application_only() {
    let (faked, other) = (unreachable_postgres(), unreachable_postgres());

    let lamport = fake(&faked);
    lamport.given(Events::one(&defined("c1", 1)));

    faked.lamport_command(subscribe("s1")).await.assert_succeeded();
    assert!(
        matches!(
            other.lamport_command(subscribe("s1")).await.result(),
            Err(lamport::CommandError::Failed(_))
        ),
        "the other application still uses PostgreSQL"
    );
    lamport.assert_appended::<StudentSubscribed>();
}

#[tokio::test]
async fn the_fake_counts_what_the_application_appended_and_not_what_was_given() {
    let app = unreachable_postgres();
    let lamport = fake(&app);
    lamport.given(Events::one(&defined("c1", 2)));

    app.lamport_command(subscribe("s1")).await.assert_succeeded();

    lamport
        .assert_appended::<StudentSubscribed>()
        .assert_appended_where::<StudentSubscribed>(|subscribed| subscribed.student == "s1")
        .assert_appended_tagged("student", "s1");
    let positions: Vec<u64> = lamport.appended().iter().map(|event| event.position.value()).collect();
    assert_eq!(positions, [1]);
    assert_eq!(
        failure(|| {
            lamport.assert_appended::<CourseDefined>();
        }),
        "expected an appended `CourseDefined`, but the application appended `StudentSubscribed` [course=c1, student=s1] at 1"
    );
    assert_eq!(
        failure(|| {
            lamport.assert_appended_where::<StudentSubscribed>(|subscribed| subscribed.student == "s2");
        }),
        "expected an appended `StudentSubscribed` that matches, but the application appended `StudentSubscribed` [course=c1, student=s1] at 1"
    );
    assert_eq!(
        failure(|| {
            lamport.assert_appended_tagged("student", "s2");
        }),
        "expected an appended event tagged student=s2, but the application appended `StudentSubscribed` [course=c1, student=s1] at 1"
    );
    assert_eq!(
        failure(|| {
            lamport.assert_nothing_appended();
        }),
        "expected nothing appended, but the application appended `StudentSubscribed` [course=c1, student=s1] at 1"
    );
}

#[tokio::test]
async fn the_fake_says_who_appended_an_event() {
    let app = in_memory();
    let lamport = fake(&app);
    lamport.given(Events::one(&defined("c1", 5)));

    app.post("/api/subscribe")
        .acting_as(&User(7))
        .header("X-Request-Id", "req-1")
        .await
        .assert_status(201);
    app.lamport_command(subscribe("s2")).await.assert_succeeded();

    lamport
        .assert_appended_by::<StudentSubscribed>(7)
        .assert_appended_by::<StudentSubscribed>("7");
    let appended = "`StudentSubscribed` [course=c1, student=s1] at 1 by 7, \
                    `StudentSubscribed` [course=c1, student=s2] at 2 by no one";
    assert_eq!(
        failure(|| {
            lamport.assert_appended_by::<StudentSubscribed>(8);
        }),
        format!("expected a `StudentSubscribed` appended by 8, but the application appended {appended}")
    );
    assert_eq!(
        failure(|| {
            lamport.assert_appended_by::<CourseDefined>(7);
        }),
        format!("expected a `CourseDefined` appended by 7, but the application appended {appended}")
    );
    let command = Metadata {
        causation: Some(Causation {
            command: CommandName::new("Subscribe").unwrap(),
            id: None,
        }),
        ..Metadata::default()
    };
    let metadata: Vec<_> = lamport.appended().into_iter().map(|event| event.metadata).collect();
    assert_eq!(
        metadata,
        [
            Metadata {
                actor: Some(Actor::new("7").unwrap()),
                correlation: Some(CorrelationId::new("req-1").unwrap()),
                ..command.clone()
            },
            command
        ]
    );
}

#[tokio::test]
async fn after_a_rejection_nothing_is_appended() {
    let app = unreachable_postgres();
    let lamport = fake(&app);
    lamport.given(Events::one(&defined("c1", 1)).and(&subscribed("s1")));

    app.lamport_command(subscribe("s2"))
        .await
        .assert_rejected(&Refused::Full);

    lamport.assert_nothing_appended();
    assert_eq!(
        failure(|| {
            lamport.assert_appended::<StudentSubscribed>();
        }),
        "expected an appended `StudentSubscribed`, but the application appended nothing"
    );
}

#[tokio::test]
async fn a_command_run_reports_how_it_ended() {
    let app = unreachable_postgres();
    fake(&app).given(Events::one(&defined("c1", 1)));

    let ran = app.lamport_command(subscribe("s1")).idempotency_key("k1").await;
    let repeated = app.lamport_command(subscribe("s1")).idempotency_key("k1").await;
    let rejected = app.lamport_command(subscribe("s2")).await;

    ran.assert_succeeded();
    repeated.assert_deduplicated();
    rejected.assert_rejected(&Refused::Full);
    assert_eq!(
        failure(|| {
            rejected.assert_succeeded();
        }),
        "`Subscribe` was rejected (the course is full), expected it to succeed"
    );
    assert_eq!(
        failure(|| {
            ran.assert_rejected(&Refused::Full);
        }),
        "`Subscribe` succeeded, expected it to be rejected (the course is full)"
    );
    assert_eq!(
        failure(|| {
            rejected.assert_rejected(&Refused::NoCourse);
        }),
        "`Subscribe` was rejected (the course is full), expected it to be rejected (no such course)"
    );
    assert_eq!(
        failure(|| {
            ran.assert_deduplicated();
        }),
        "`Subscribe` succeeded, expected it to be answered from an earlier run under its idempotency key"
    );
    assert_eq!(
        failure(|| {
            repeated.assert_succeeded();
        }),
        "`Subscribe` was answered from an earlier run under its idempotency key, expected it to succeed"
    );
}

#[tokio::test]
async fn concurrent_runs_keep_the_capacity_rule_in_memory() {
    let app = unreachable_postgres();
    let lamport = fake(&app);
    lamport.given(Events::one(&defined("c1", 1)));

    let runs = concurrently([
        app.lamport_command(subscribe("s1")),
        app.lamport_command(subscribe("s2")),
    ])
    .await;

    let succeeded = runs.iter().filter(|run| run.result().is_ok()).count();
    assert_eq!(succeeded, 1);
    assert_eq!(lamport.appended().len(), 1);
}

mod slow {
    use lamport::config::Lamport;
    use lamport::testing::{RunsCommands, concurrently};
    use lamport::{Append, CommandError, ContextName, ContextTables, Events, LamportServiceProvider, Position, Store};
    use laravel::db;
    use laravel::testing::prelude::*;

    use crate::courses::{Refused, defined, subscribe};
    use crate::support::committed::{COMMITTED, committed_database, drop_tables};

    const STUDENTS: [&str; 10] = ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"];

    /// The context this test process races in, so runs at once never drop each other's tables.
    fn context() -> String {
        format!("commands_race_{}", std::process::id())
    }

    fn racing() -> Application {
        crate::support::committing_config()
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_env("LAMPORT_CONTEXT", context())
            .with_env("LAMPORT_CONNECTION", COMMITTED)
            .create()
    }

    #[laravel::test(app = racing)]
    async fn of_ten_students_racing_for_one_seat_on_postgres_exactly_one_gets_it(app: Application) {
        committed_database(&app).await;
        let config = app.config().section::<Lamport>().contexts[&context()].clone();
        let name = ContextName::new(context()).unwrap();
        let tables = ContextTables {
            connection: config.connection,
            ..ContextTables::new(&name).unwrap()
        };
        drop_tables(&tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap();
        let store = app.resolve::<Store>().await;
        let course = Append {
            events: Events::one(&defined("c1", 1)).into_new_events().unwrap(),
            ..Append::default()
        };
        store.append(&name, &course).await.unwrap();

        let runs = concurrently(STUDENTS.map(|student| app.lamport_command(subscribe(student)))).await;

        let succeeded = runs.iter().filter(|run| run.result().is_ok()).count();
        let full = runs
            .iter()
            .filter(|run| run.result() == &Err(CommandError::Rejected(Refused::Full)))
            .count();
        assert_eq!((succeeded, full), (1, 9));
        let head = store.read(&name, &[], Position::ZERO, None).await.unwrap().head;
        assert_eq!(head, Position::new(2));
        drop_tables(&tables).await;
    }
}
