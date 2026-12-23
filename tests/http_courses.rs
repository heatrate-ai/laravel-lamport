//! Courses over HTTP: defining them and subscribing students, under the capacity rule.
//!
//! Each case is written once against the workbench's routes and run on both stores. What was
//! appended is read through [`Store`], so a case checks the same things on each.

use lamport::testing::concurrently;
use lamport::{ContextName, Limits, Position, Store, StoredEvent};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

use crate::support::database_url;
use crate::workbench;
use crate::workbench::auth::token;
use crate::workbench::events::{CourseDefined, StudentSubscribed};

/// Runs each case on both stores, as `memory::<case>` and `slow::postgres::<case>`.
macro_rules! on_both_stores {
    ($($case:ident),* $(,)?) => {
        mod memory {
            $(
                #[laravel::test(app = super::in_memory)]
                async fn $case(app: laravel::Application) {
                    super::$case(app).await;
                }
            )*
        }

        mod slow {
            mod postgres {
                $(
                    #[laravel::test(app = super::super::on_postgres)]
                    async fn $case(app: laravel::Application) {
                        super::super::$case(app).await;
                    }
                )*
            }
        }
    };
}

on_both_stores!(
    a_course_is_defined_with_its_seats,
    a_course_is_defined_once_and_with_a_seat,
    students_subscribe_until_the_course_is_full,
    a_student_subscribes_once_and_only_to_a_defined_course,
    a_course_defined_again_under_its_idempotency_key_is_answered_as_the_first_time,
    students_who_send_the_same_idempotency_key_each_define_their_own_course,
    a_guest_cannot_subscribe,
    a_student_subscribes_only_themselves,
    a_subscription_with_an_idempotency_key_is_accepted_then_carried_out_once,
    a_durable_subscription_the_course_refuses_ends_rejected,
    an_idempotency_key_names_one_subscription_of_a_student,
    students_who_send_the_same_idempotency_key_each_get_their_own_subscription,
    an_event_records_the_request_id_the_response_carries,
    an_event_a_worker_appends_records_the_request_that_submitted_its_command,
    the_history_says_who_did_what_and_when,
    a_courses_history_is_for_students_and_its_own,
    a_request_for_something_over_the_limits_stores_nothing,
);

/// Returns the workbench keeping its events in memory, without a database.
pub fn in_memory() -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

/// Returns the workbench keeping its events in `PostgreSQL`.
fn on_postgres() -> Application {
    with_database("postgres")
}

/// Returns the workbench on a copy of a `PostgreSQL` test database, which never commits, keeping
/// its events in `store`.
pub fn with_database(store: &str) -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", store)
        .with_env("DATABASE_URL", database_url("lamport_workbench_test"))
        .refresh_database()
        .create()
}

pub async fn define(app: &Application, course: &str, capacity: u32) -> TestResponse {
    app.post("/api/courses")
        .json(json!({ "course": course, "capacity": capacity }))
        .await
}

/// Defines a course as a student, under an idempotency key.
async fn define_once(app: &Application, course: &str, student: &str, key: &str) -> TestResponse {
    app.post("/api/courses")
        .token(token(student))
        .header("Idempotency-Key", key)
        .json(json!({ "course": course, "capacity": 2 }))
        .await
}

/// Subscribes a student, who sends the request with their own token.
pub async fn subscribe(app: &Application, course: &str, student: &str) -> TestResponse {
    app.post(format!("/api/courses/{course}/subscriptions"))
        .token(token(student))
        .await
}

/// Subscribes a student durably: the request carries an idempotency key.
pub async fn subscribe_durably(app: &Application, course: &str, student: &str, key: &str) -> TestResponse {
    app.post(format!("/api/courses/{course}/subscriptions"))
        .token(token(student))
        .header("Idempotency-Key", key)
        .await
}

/// Asks for a course's history as a student.
pub async fn history(app: &Application, course: &str) -> TestResponse {
    app.get(format!("/api/courses/{course}/history"))
        .token(token("ada"))
        .await
}

/// Works the inbox as a worker does, until no command is left.
pub async fn work(app: &Application) {
    app.command("lamport:work --stop-when-empty").await.assert_successful();
}

/// Returns every event in the application's default context.
async fn stored(app: &Application) -> Vec<StoredEvent> {
    app.resolve::<Store>()
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap()
        .events
}

/// Returns the students subscribed to `course`, in the order they subscribed.
async fn students(app: &Application, course: &str) -> Vec<String> {
    stored(app)
        .await
        .iter()
        .filter_map(|event| event.decode::<StudentSubscribed>().unwrap())
        .filter(|subscribed| subscribed.course == course)
        .map(|subscribed| subscribed.student)
        .collect()
}

async fn a_course_is_defined_with_its_seats(app: Application) {
    define(&app, "rust-101", 2)
        .await
        .assert_created()
        .assert_json(json!({ "course": "rust-101", "capacity": 2 }));

    let stored = stored(&app).await;
    assert_eq!(stored.len(), 1);
    let defined = stored[0].decode::<CourseDefined>().unwrap().unwrap();
    assert_eq!((defined.course.as_str(), defined.capacity), ("rust-101", 2));
}

async fn a_course_is_defined_once_and_with_a_seat(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();

    define(&app, "rust-101", 3)
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "the course rust-101 is already defined" }));
    define(&app, "go-101", 0)
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "a course needs at least one seat" }));

    assert_eq!(stored(&app).await.len(), 1);
}

async fn students_subscribe_until_the_course_is_full(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();

    subscribe(&app, "rust-101", "ada")
        .await
        .assert_created()
        .assert_json(json!({ "course": "rust-101", "student": "ada" }));
    subscribe(&app, "rust-101", "grace").await.assert_created();
    subscribe(&app, "rust-101", "linus")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "the course rust-101 is full" }));

    assert_eq!(students(&app, "rust-101").await, ["ada", "grace"]);
}

async fn a_student_subscribes_once_and_only_to_a_defined_course(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    subscribe(&app, "rust-101", "ada").await.assert_created();

    subscribe(&app, "rust-101", "ada")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "ada is already subscribed to rust-101" }));
    subscribe(&app, "go-101", "ada")
        .await
        .assert_status(422)
        .assert_json(json!({ "message": "there is no course go-101" }));

    assert_eq!(students(&app, "rust-101").await, ["ada"]);
    assert_eq!(students(&app, "go-101").await.len(), 0);
}

async fn a_course_defined_again_under_its_idempotency_key_is_answered_as_the_first_time(app: Application) {
    for _ in 0..2 {
        define_once(&app, "rust-101", "ada", "req-1").await.assert_created();
    }

    assert_eq!(stored(&app).await.len(), 1);
    define(&app, "rust-101", 2).await.assert_status(422);
}

async fn students_who_send_the_same_idempotency_key_each_define_their_own_course(app: Application) {
    define_once(&app, "rust-101", "ada", "req-1").await.assert_created();
    define_once(&app, "go-101", "grace", "req-1").await.assert_created();

    for course in ["rust-101", "go-101"] {
        subscribe(&app, course, "linus").await.assert_created();
    }
}

async fn a_guest_cannot_subscribe(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    let subscriptions = "/api/courses/rust-101/subscriptions";

    for guest in [
        app.post(subscriptions),
        app.post(subscriptions).token("ada"),
        app.post(subscriptions).token(token("")),
        app.post(subscriptions).header("Idempotency-Key", "req-1"),
    ] {
        guest.json(json!({ "student": "ada" })).await.assert_unauthorized();
    }

    work(&app).await;
    assert_eq!(students(&app, "rust-101").await.len(), 0);
}

async fn a_student_subscribes_only_themselves(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();

    app.post("/api/courses/rust-101/subscriptions")
        .token(token("ada"))
        .json(json!({ "student": "grace" }))
        .await
        .assert_created()
        .assert_json(json!({ "course": "rust-101", "student": "ada" }));

    assert_eq!(students(&app, "rust-101").await, ["ada"]);
}

async fn a_subscription_with_an_idempotency_key_is_accepted_then_carried_out_once(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();

    let accepted = subscribe_durably(&app, "rust-101", "ada", "req-1").await;
    let repeated = subscribe_durably(&app, "rust-101", "ada", "req-1").await;

    accepted.assert_accepted().assert_json_path("status", "pending");
    let command = accepted.json()["command"].clone();
    assert!(command.is_i64(), "{command}");
    repeated
        .assert_accepted()
        .assert_json(json!({ "command": command, "status": "pending" }));
    assert_eq!(
        students(&app, "rust-101").await.len(),
        0,
        "nothing is carried out before a worker runs"
    );

    work(&app).await;

    subscribe_durably(&app, "rust-101", "ada", "req-1")
        .await
        .assert_accepted()
        .assert_json(json!({ "command": command, "status": "done" }));
    work(&app).await;
    assert_eq!(students(&app, "rust-101").await, ["ada"]);
}

async fn a_durable_subscription_the_course_refuses_ends_rejected(app: Application) {
    define(&app, "rust-101", 1).await.assert_created();
    subscribe(&app, "rust-101", "ada").await.assert_created();

    subscribe_durably(&app, "rust-101", "grace", "req-1")
        .await
        .assert_accepted()
        .assert_json_path("status", "pending");
    work(&app).await;

    subscribe_durably(&app, "rust-101", "grace", "req-1")
        .await
        .assert_accepted()
        .assert_json_path("status", "rejected");
    assert_eq!(students(&app, "rust-101").await, ["ada"]);
}

async fn an_idempotency_key_names_one_subscription_of_a_student(app: Application) {
    for course in ["rust-101", "go-101"] {
        define(&app, course, 2).await.assert_created();
    }
    subscribe_durably(&app, "rust-101", "ada", "req-1")
        .await
        .assert_accepted();

    subscribe_durably(&app, "go-101", "ada", "req-1")
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "invalid input: the idempotency key req-1 was submitted before for another command"
        }));
}

async fn students_who_send_the_same_idempotency_key_each_get_their_own_subscription(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    let mut commands = Vec::new();

    for student in ["ada", "grace"] {
        let accepted = subscribe_durably(&app, "rust-101", student, "req-1").await;
        accepted.assert_accepted().assert_json_path("status", "pending");
        commands.push(accepted.json()["command"].clone());
    }
    work(&app).await;

    assert_ne!(commands[0], commands[1]);
    for (student, command) in ["ada", "grace"].into_iter().zip(&commands) {
        subscribe_durably(&app, "rust-101", student, "req-1")
            .await
            .assert_accepted()
            .assert_json(json!({ "command": command, "status": "done" }));
    }
    assert_eq!(students(&app, "rust-101").await, ["ada", "grace"]);
}

/// Sends five students after a course's one seat at once, and returns the statuses in order.
async fn race_for_the_last_seat(app: &Application) -> Vec<u16> {
    race(app, 5, 1).await
}

/// Sends `students` after a course's `seats` at once, and returns the statuses in order.
async fn race(app: &Application, students: u32, seats: u32) -> Vec<u16> {
    define(app, "rust-101", seats).await.assert_created();

    let responses = concurrently((0..students).map(|student| {
        app.post("/api/courses/rust-101/subscriptions")
            .token(token(&format!("student-{student}")))
    }))
    .await;

    let mut statuses: Vec<u16> = responses.iter().map(|response| response.status().as_u16()).collect();
    statuses.sort_unstable();
    statuses
}

mod race {
    use laravel::testing::prelude::*;

    use super::race_for_the_last_seat;

    /// The answers when one student gets the seat and the others are refused.
    const ONE_SEAT: [u16; 5] = [201, 422, 422, 422, 422];

    #[laravel::test(app = super::in_memory)]
    async fn of_students_racing_for_the_last_seat_exactly_one_gets_it(app: Application) {
        assert_eq!(race_for_the_last_seat(&app).await, ONE_SEAT);
    }

    /// The same races on `PostgreSQL`, on a database that commits: the requests meet there only if
    /// each has a connection of its own.
    mod slow {
        use lamport::{ContextName, ContextTables};
        use laravel::db;
        use laravel::testing::prelude::*;

        use crate::support::database_url;
        use crate::workbench;

        /// Returns the context `race` runs in, its own per race and test process.
        fn context(race: &str) -> ContextName {
            ContextName::new(format!("workbench_{race}_{}", std::process::id())).unwrap()
        }

        /// Returns the workbench on a database that commits, with `race`'s context as its default.
        fn committing(race: &str) -> Application {
            workbench::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_env("LAMPORT_STORE", "postgres")
                .with_env("DATABASE_URL", database_url("postgres"))
                .with_env("LAMPORT_CONTEXT", context(race).as_str())
                .create()
        }

        fn for_the_last_seat() -> Application {
            committing("race")
        }

        fn of_a_crowd() -> Application {
            committing("crowd")
        }

        /// Sends `students` after `seats` in tables made for `race`, and dropped after it.
        async fn race(app: &Application, race: &str, students: u32, seats: u32) -> Vec<u16> {
            let tables = ContextTables::new(&context(race)).unwrap();
            db::transaction(async |tx| {
                lamport::drop_context_tables(tx, &tables).await?;
                lamport::create_context_tables(tx, &tables).await
            })
            .await
            .unwrap();

            let statuses = super::super::race(app, students, seats).await;

            db::transaction(async |tx| lamport::drop_context_tables(tx, &tables).await)
                .await
                .unwrap();
            statuses
        }

        #[laravel::test(app = for_the_last_seat)]
        async fn of_students_racing_for_the_last_seat_exactly_one_gets_it(app: Application) {
            assert_eq!(race(&app, "race", 5, 1).await, super::ONE_SEAT);
        }

        /// At the defaults, a student who loses a seat to another learns that the course is full:
        /// none is told to ask again.
        #[laravel::test(app = of_a_crowd)]
        async fn of_200_students_racing_for_10_seats_none_is_told_to_ask_again(app: Application) {
            let statuses = race(&app, "crowd", 200, 10).await;

            let answered = |status: u16| statuses.iter().filter(|answer| **answer == status).count();
            assert_eq!(
                (answered(201), answered(422), answered(409)),
                (10, 190, 0),
                "{statuses:?}"
            );
        }
    }
}

/// The framework keeps a client's `X-Request-Id`, and gives a request without one an id.
async fn an_event_records_the_request_id_the_response_carries(app: Application) {
    let without_id = define(&app, "rust-101", 2).await;
    let with_id = app
        .post("/api/courses/rust-101/subscriptions")
        .token(token("ada"))
        .header("X-Request-Id", "req-1")
        .await;

    without_id.assert_created();
    with_id.assert_created().assert_header("X-Request-Id", "req-1");
    let given = without_id.header("X-Request-Id").expect("the response carries an id");
    let recorded: Vec<(Option<String>, Option<String>)> = stored(&app)
        .await
        .into_iter()
        .map(|event| event.metadata)
        .map(|by| {
            (
                by.actor.map(|actor| actor.to_string()),
                by.correlation.map(|id| id.to_string()),
            )
        })
        .collect();
    assert_eq!(
        recorded,
        [
            (None, Some(given.to_owned())),
            (Some("ada".to_owned()), Some("req-1".to_owned())),
        ]
    );
}

async fn an_event_a_worker_appends_records_the_request_that_submitted_its_command(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();
    let accepted = subscribe_durably(&app, "rust-101", "ada", "key-1").await;

    work(&app).await;

    let given = accepted.header("X-Request-Id").expect("the response carries an id");
    let by = stored(&app).await.pop().unwrap().metadata;
    let causation = by.causation.unwrap();
    assert_eq!(by.actor.unwrap().as_str(), "ada");
    assert_eq!(by.correlation.unwrap().as_str(), given);
    assert_eq!(causation.command.as_str(), "Subscribe");
    assert_eq!(json!(causation.id.unwrap().value()), accepted.json()["command"]);
}

/// A subscription made in its request and one a worker carried out later both name their student,
/// their request, and their command. Laravel exports no traces here, so no event has one.
async fn the_history_says_who_did_what_and_when(app: Application) {
    let at = |time: &str| app.travel_to(time.parse::<Timestamp>().unwrap());
    at("2026-12-14T09:00:00Z");
    let defined = define(&app, "rust-101", 2).await;
    at("2026-12-14T09:01:00Z");
    let direct = subscribe(&app, "rust-101", "ada").await;
    at("2026-12-14T09:02:00Z");
    let durable = subscribe_durably(&app, "rust-101", "grace", "key-1").await;
    at("2026-12-14T09:05:00Z");
    work(&app).await;

    let history = history(&app, "rust-101").await;

    let request = |response: &TestResponse| response.header("X-Request-Id").expect("an id").to_owned();
    history.assert_ok().assert_exact_json(json!([
        {
            "event": "CourseDefined",
            "email": null,
            "actor": null,
            "correlation": request(&defined),
            "causation": { "command": "DefineCourse", "id": null },
            "trace": null,
            "recorded_at": "2026-12-14T09:00:00Z",
        },
        {
            "event": "StudentSubscribed",
            "email": "ada@example.com",
            "actor": "ada",
            "correlation": request(&direct),
            "causation": { "command": "Subscribe", "id": null },
            "trace": null,
            "recorded_at": "2026-12-14T09:01:00Z",
        },
        {
            "event": "StudentSubscribed",
            "email": "grace@example.com",
            "actor": "grace",
            "correlation": request(&durable),
            "causation": { "command": "Subscribe", "id": durable.json()["command"] },
            "trace": null,
            "recorded_at": "2026-12-14T09:05:00Z",
        },
    ]));
}

async fn a_courses_history_is_for_students_and_its_own(app: Application) {
    define(&app, "rust-101", 2).await.assert_created();

    app.get("/api/courses/rust-101/history").await.assert_unauthorized();
    history(&app, "go-101").await.assert_ok().assert_exact_json(json!([]));
    history(&app, &"x".repeat(300)).await.assert_status(422);
}

/// A student's long name makes the payload too long, of the event and of the durable command. The
/// email, though kept apart from it, counts too.
async fn a_request_for_something_over_the_limits_stores_nothing(app: Application) {
    let store = (*app.resolve::<Store>().await).clone();
    let limit = |limits: Limits| app.swap(store.clone().with_limits(limits));
    define(&app, "rust-101", 2).await.assert_created();
    let long = "a".repeat(50);

    limit(Limits {
        max_payload_bytes: 60,
        ..Limits::default()
    });
    subscribe(&app, "rust-101", &long)
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "invalid input: the event `StudentSubscribed` has a payload of 158 bytes, over the limit of 60"
        }));
    subscribe_durably(&app, "rust-101", &long, "req-1")
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "invalid input: the command `Subscribe` has a payload of 158 bytes, over the limit of 60"
        }));

    limit(Limits {
        max_tags: 1,
        ..Limits::default()
    });
    subscribe(&app, "rust-101", "ada")
        .await
        .assert_status(422)
        .assert_json(json!({
            "message": "invalid input: the event `StudentSubscribed` has 2 tags, over the limit of 1"
        }));

    limit(Limits::default());
    work(&app).await;
    assert_eq!(students(&app, "rust-101").await.len(), 0);
}
