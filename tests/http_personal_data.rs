//! Personal data over HTTP: a subscription keeps its student's email until the student is erased,
//! and everything else goes on as before.

use lamport::config::Lamport;
use lamport::testing::{project, replay};
use lamport::{ContextName, Store, Tag};
use laravel::testing::prelude::*;

use crate::http_courses::{define, history, subscribe, subscribe_durably, work};
use crate::http_roster::assert_roster;
use crate::workbench::processors::CourseRoster;

/// Erases the personal data of `student`: with the console command, or on the memory store, which
/// a console command has none of, from the application's own process.
async fn erase(app: &Application, student: &str) {
    if laravel::config().section::<Lamport>().store.to_string() == "memory" {
        lamport::erase(Tag::new("student", student).unwrap()).await.unwrap();
    } else {
        app.command(&format!("lamport:erase student {student}"))
            .await
            .assert_successful();
    }
}

/// Returns the actor and the email of each subscription in the history of `rust-101`.
async fn emails(app: &Application) -> Vec<(String, Option<String>)> {
    let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
    let history = history(app, "rust-101").await;
    history.assert_ok();
    let events = history.json();
    events
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["event"] == "StudentSubscribed")
        .map(|event| (text(&event["actor"]).unwrap(), text(&event["email"])))
        .collect()
}

/// A student and the email the history should show for them.
fn of(student: &str, email: Option<&str>) -> (String, Option<String>) {
    (student.to_owned(), email.map(str::to_owned))
}

async fn the_history_shows_a_students_email_until_they_are_erased(app: Application) {
    define(&app, "rust-101", 3).await.assert_created();
    subscribe(&app, "rust-101", "ada").await.assert_created();
    subscribe_durably(&app, "rust-101", "grace", "req-1")
        .await
        .assert_accepted();
    work(&app).await;
    let before = emails(&app).await;

    erase(&app, "ada").await;

    assert_eq!(
        before,
        [
            of("ada", Some("ada@example.com")),
            of("grace", Some("grace@example.com"))
        ]
    );
    assert_eq!(
        emails(&app).await,
        [of("ada", None), of("grace", Some("grace@example.com"))]
    );
}

async fn an_erased_student_keeps_their_seat_and_others_still_subscribe(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    subscribe(&app, "rust-101", "ada").await.assert_created();

    erase(&app, "ada").await;

    subscribe(&app, "rust-101", "ada")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "ada is already subscribed to rust-101" }));
    subscribe(&app, "rust-101", "grace").await.assert_created();
    subscribe(&app, "rust-101", "linus")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "the course rust-101 is full" }));
}

async fn a_subscription_waiting_when_its_student_is_erased_never_runs(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    subscribe_durably(&app, "rust-101", "ada", "req-1")
        .await
        .assert_accepted();

    erase(&app, "ada").await;
    work(&app).await;

    let store = app.resolve::<Store>().await;
    let dead = store.dead_letters(&ContextName::default()).await.unwrap();
    assert_eq!(
        dead.iter().map(|letter| letter.error.as_str()).collect::<Vec<_>>(),
        ["the personal data of its subject `student` was erased before it ran"]
    );
    assert_eq!(emails(&app).await, []);
}

/// The roster is a table, so even the case that keeps events in memory needs `PostgreSQL`.
async fn the_roster_stays_as_it_was_and_builds_again_after_a_student_is_erased(app: Application) {
    define(&app, "rust-101", 3).await.assert_created();
    subscribe(&app, "rust-101", "ada").await.assert_created();
    project::<CourseRoster>().await;
    erase(&app, "ada").await;
    subscribe(&app, "rust-101", "grace").await.assert_created();
    project::<CourseRoster>().await;
    assert_roster(&app, "rust-101", &["ada", "grace"]).await;
    replay::<CourseRoster>().await;

    assert_roster(&app, "rust-101", &["ada", "grace"]).await;
}

macro_rules! cases {
    ($create:path: $($case:ident),* $(,)?) => {
        $(
            #[laravel::test(app = $create)]
            async fn $case(app: laravel::Application) {
                crate::http_personal_data::$case(app).await;
            }
        )*
    };
}

mod memory {
    cases!(crate::http_courses::in_memory:
        the_history_shows_a_students_email_until_they_are_erased,
        an_erased_student_keeps_their_seat_and_others_still_subscribe,
        a_subscription_waiting_when_its_student_is_erased_never_runs,
    );
}

mod slow {
    mod memory {
        fn create() -> laravel::Application {
            crate::http_courses::with_database("memory")
        }

        cases!(create: the_roster_stays_as_it_was_and_builds_again_after_a_student_is_erased);
    }

    mod postgres {
        fn create() -> laravel::Application {
            crate::http_courses::with_database("postgres")
        }

        cases!(create:
            the_history_shows_a_students_email_until_they_are_erased,
            an_erased_student_keeps_their_seat_and_others_still_subscribe,
            a_subscription_waiting_when_its_student_is_erased_never_runs,
            the_roster_stays_as_it_was_and_builds_again_after_a_student_is_erased,
        );
    }
}
