//! The course roster over HTTP: a read model the processor `CourseRoster` keeps, parking a
//! course's subscriptions while one of them fails.
//!
//! The roster is a table, so even the cases that keep events in memory need `PostgreSQL`.

use lamport::testing::{project, replay};
use laravel::db::{self, col, values};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

use crate::http_courses::{define, subscribe};
use crate::workbench::processors::CourseRoster;

async fn assert_roster(app: &Application, course: &str, students: &[&str]) {
    app.get(format!("/api/courses/{course}/roster"))
        .await
        .assert_ok()
        .assert_exact_json(json!(students));
}

async fn the_roster_lists_a_courses_students_once_the_processor_has_applied_them(app: Application) {
    for course in ["rust-101", "go-101"] {
        define(&app, course, 10).await.assert_created();
    }
    for (course, student) in [("rust-101", "grace"), ("go-101", "linus"), ("rust-101", "ada")] {
        subscribe(&app, course, student).await.assert_created();
    }
    assert_roster(&app, "rust-101", &[]).await;

    project::<CourseRoster>().await;

    assert_roster(&app, "rust-101", &["grace", "ada"]).await;
    assert_roster(&app, "go-101", &["linus"]).await;
}

async fn a_replay_builds_the_roster_again_from_the_events(app: Application) {
    define(&app, "rust-101", 10).await.assert_created();
    subscribe(&app, "rust-101", "grace").await.assert_created();
    project::<CourseRoster>().await;
    subscribe(&app, "rust-101", "ada").await.assert_created();
    project::<CourseRoster>().await;
    db::table("course_roster")
        .insert(values! { course: "rust-101", student: "never-subscribed" })
        .await
        .unwrap();
    assert_roster(&app, "rust-101", &["grace", "ada", "never-subscribed"]).await;

    replay::<CourseRoster>().await;

    assert_roster(&app, "rust-101", &["grace", "ada"]).await;
}

async fn a_course_whose_event_fails_waits_while_the_others_go_on_and_catches_up_in_order(app: Application) {
    let start: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    app.travel_to(start);
    for course in ["rust-101", "go-101"] {
        define(&app, course, 10).await.assert_created();
    }
    db::table("course_roster")
        .insert(values! { course: "rust-101", student: "ada" })
        .await
        .unwrap();
    for (course, student) in [
        ("rust-101", "grace"),
        ("rust-101", "ada"),
        ("go-101", "linus"),
        ("rust-101", "alan"),
    ] {
        subscribe(&app, course, student).await.assert_created();
    }

    lamport::process().await.unwrap();

    assert_roster(&app, "go-101", &["linus"]).await;
    assert_roster(&app, "rust-101", &["ada", "grace"]).await;
    let parked = lamport::parked(Some("CourseRoster")).await.unwrap();
    assert_eq!(
        parked[0]
            .failures
            .iter()
            .map(|failure| (failure.attempts, failure.waiting))
            .collect::<Vec<_>>(),
        [(1, 1)],
        "ada's subscription failed, and alan's waits for it"
    );

    db::table("course_roster")
        .filter(col("student").eq("ada"))
        .delete()
        .await
        .unwrap();
    app.travel_to(start + std::time::Duration::from_secs(10));
    lamport::process().await.unwrap();

    assert_roster(&app, "rust-101", &["grace", "ada", "alan"]).await;
    project::<CourseRoster>().await;
}

mod slow {
    mod memory {
        use laravel::testing::prelude::*;

        fn create() -> Application {
            crate::http_courses::with_database("memory")
        }

        #[laravel::test(app = create)]
        async fn a_course_whose_event_fails_waits_while_the_others_go_on_and_catches_up_in_order(app: Application) {
            super::super::a_course_whose_event_fails_waits_while_the_others_go_on_and_catches_up_in_order(app).await;
        }

        #[laravel::test(app = create)]
        async fn the_roster_lists_a_courses_students_once_the_processor_has_applied_them(app: Application) {
            super::super::the_roster_lists_a_courses_students_once_the_processor_has_applied_them(app).await;
        }

        #[laravel::test(app = create)]
        async fn a_replay_builds_the_roster_again_from_the_events(app: Application) {
            super::super::a_replay_builds_the_roster_again_from_the_events(app).await;
        }
    }

    mod postgres {
        use laravel::testing::prelude::*;

        fn create() -> Application {
            crate::http_courses::with_database("postgres")
        }

        #[laravel::test(app = create)]
        async fn a_course_whose_event_fails_waits_while_the_others_go_on_and_catches_up_in_order(app: Application) {
            super::super::a_course_whose_event_fails_waits_while_the_others_go_on_and_catches_up_in_order(app).await;
        }

        #[laravel::test(app = create)]
        async fn the_roster_lists_a_courses_students_once_the_processor_has_applied_them(app: Application) {
            super::super::the_roster_lists_a_courses_students_once_the_processor_has_applied_them(app).await;
        }

        #[laravel::test(app = create)]
        async fn a_replay_builds_the_roster_again_from_the_events(app: Application) {
            super::super::a_replay_builds_the_roster_again_from_the_events(app).await;
        }
    }
}
