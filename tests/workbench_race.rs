//! The workbench's `race`, on faked answers: they can break the capacity rule, as the workbench's
//! own routes never should.

use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

use crate::workbench;
use crate::workbench::auth::token;

fn in_memory() -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

/// Answers as a workbench that lets `admitted` students in, and the others with `refusal`.
fn workbench_admitting(admitted: usize, refusal: u16) -> client::HttpFake {
    let asked = AtomicUsize::new(0);
    client::fake()
        .with("*/subscriptions", move |_: &Request| {
            if asked.fetch_add(1, Ordering::Relaxed) < admitted {
                201
            } else {
                refusal
            }
        })
        .with("*/api/courses", 201)
        .prevent_stray_requests()
}

#[laravel::test(app = in_memory)]
async fn a_race_passes_when_exactly_the_seats_are_taken(app: Application) {
    let http = workbench_admitting(3, 422);

    app.command("race --students 20 --seats 3")
        .await
        .assert_successful()
        .assert_error_output_contains("3 of 20 students got one of the 3 seats")
        .assert_error_output_contains("The slowest answer took");

    // The course, then each student.
    http.assert_sent_count(21);
}

#[laravel::test(app = in_memory)]
async fn each_student_races_under_a_token_of_their_own(app: Application) {
    let http = workbench_admitting(1, 422);

    app.command("race --students 2 --seats 1").await.assert_successful();

    for student in ["student-0", "student-1"] {
        let bearer = format!("Bearer {}", token(student));
        http.assert_sent(|request| request.header("authorization") == Some(bearer.as_str()));
    }
}

#[laravel::test(app = in_memory)]
async fn a_race_fails_when_the_course_is_oversold(app: Application) {
    let _http = workbench_admitting(4, 422);

    app.command("race --students 20 --seats 3")
        .await
        .assert_failed()
        .assert_error_output_contains("4 of 20 students got one of the 3 seats");
}

#[laravel::test(app = in_memory)]
async fn a_race_fails_when_seats_are_left(app: Application) {
    let _http = workbench_admitting(2, 422);

    app.command("race --students 20 --seats 3").await.assert_failed();
}

#[laravel::test(app = in_memory)]
async fn a_race_fails_when_the_server_does(app: Application) {
    let _http = workbench_admitting(3, 500);

    app.command("race --students 20 --seats 3")
        .await
        .assert_failed()
        .assert_output_contains("500");
}

#[laravel::test(app = in_memory)]
async fn a_race_with_seats_for_everyone_lets_everyone_in(app: Application) {
    let _http = workbench_admitting(5, 422);

    app.command("race --students 5 --seats 10").await.assert_successful();
}

#[laravel::test(app = in_memory)]
async fn a_race_without_a_server_says_how_to_start_one(app: Application) {
    let _http = client::fake().with("*", client::failed_connection());

    app.command("race")
        .await
        .assert_failed()
        .assert_error_output_contains("cargo workbench start");
}

/// A `409` says that a student lost to the others on every rerun, not whether a seat is left.
#[laravel::test(app = in_memory)]
async fn a_student_who_meets_a_conflict_asks_again(app: Application) {
    let asked = AtomicUsize::new(0);
    let _http = client::fake()
        .with("*/subscriptions", move |_: &Request| {
            match asked.fetch_add(1, Ordering::Relaxed) {
                0..2 => 409,
                2..4 => 201,
                _ => 422,
            }
        })
        .with("*/api/courses", 201);

    app.command("race --students 5 --seats 2")
        .await
        .assert_successful()
        .assert_error_output_contains("2 conflicts");
}

#[laravel::test(app = in_memory)]
async fn a_race_of_conflicts_alone_ends_and_fails(app: Application) {
    let http = client::fake().with("*/subscriptions", 409).with("*/api/courses", 201);

    app.command("race --students 5 --seats 2").await.assert_failed();

    // The course, then three tries a student: each conflict takes another student's subscription,
    // and a course of two seats has two.
    http.assert_sent_count(16);
}

/// Each race has a course of its own, named after the application's time.
#[laravel::test(app = in_memory)]
async fn a_race_can_follow_another(app: Application) {
    let http = workbench_admitting(2, 422);

    for microsecond in [1_000_001, 1_000_002] {
        app.travel_to(Timestamp::from_microsecond(microsecond).unwrap());
        app.command("race --students 1 --seats 1").await.assert_successful();

        let course = format!("/api/courses/race-{microsecond}/subscriptions");
        http.assert_sent(|request| request.url().ends_with(&course));
    }
}
