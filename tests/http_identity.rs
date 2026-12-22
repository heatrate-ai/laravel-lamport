//! Who's asking, over HTTP: a request that runs or submits a command says who sent it, through one
//! of Lamport's route middleware, or the command does not run.
//!
//! Each case is written once and run on both stores. The routes that say it wrongly are added
//! here, to the workbench's own.

use lamport::http::{Anonymous, Record};
use lamport::{ContextName, Position, Store, StoredEvent};
use laravel::auth::Authenticate;
use laravel::console::command;
use laravel::foundation::ApplicationBuilder;
use laravel::queue::{Queueable, job};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;

use crate::support::database_url;
use crate::workbench;
use crate::workbench::auth::{Student, Tokens, token};
use crate::workbench::commands::DefineCourse;
use crate::workbench::http;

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
    a_route_without_lamports_middleware_runs_no_command,
    a_route_without_lamports_middleware_submits_no_command,
    record_before_the_guard_fails_the_request_and_names_the_order,
    record_fails_a_request_without_a_user_unless_guests_may_pass,
    a_guest_who_may_pass_is_recorded_as_anonymous,
    a_route_without_a_guard_is_recorded_as_anonymous,
    a_console_command_runs_a_command_without_being_asked,
    a_workers_attempt_runs_as_the_student_who_submitted_it,
    a_job_runs_commands_as_the_request_that_dispatched_it,
    a_job_of_a_request_nobody_recorded_runs_no_command,
);

/// Defines a course from a queue, as a job a request dispatches.
#[derive(Queueable)]
pub struct DefineLater {
    course: String,
}

#[job]
impl DefineLater {
    async fn handle(self) -> laravel::Result<()> {
        lamport::execute(DefineCourse {
            course: self.course,
            capacity: 2,
        })
        .await?;
        Ok(())
    }
}

/// Dispatches the job that defines the course.
async fn define_later(Params(course): Params<String>) -> laravel::Result<StatusCode> {
    DefineLater { course }.dispatch().await?;
    Ok(StatusCode::ACCEPTED)
}

/// Define a course from the console.
#[command("identity:define")]
async fn define_from_the_console(course: String) -> laravel::Result<()> {
    lamport::execute(DefineCourse { course, capacity: 2 }).await?;
    Ok(())
}

/// The workbench, with routes that say who's asking in each way, and in no way.
fn routed() -> ApplicationBuilder {
    workbench::configure().with_routing(|routing, _| {
        routing.api(|route| {
            route.post("/bare/courses", http::define);
            route.post("/bare/jobs/{course}", define_later);
            route
                .post("/unrecorded/courses/{course}/subscriptions", http::subscribe)
                .middleware(Authenticate::via::<Tokens>());
            route
                .post("/misordered/courses", http::define)
                .middleware((Record::<Student>::new(), Authenticate::via::<Tokens>()));
            route
                .post("/students/courses", http::define)
                .middleware((Authenticate::via::<Tokens>().optional(), Record::<Student>::new()));
            route.post("/open/courses", http::define).middleware(Anonymous);
            route.post("/jobs/{course}", define_later).middleware((
                Authenticate::via::<Tokens>().optional(),
                Record::<Student>::new().or_anonymous(),
            ));
        });
    })
}

fn in_memory() -> Application {
    routed()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

fn on_postgres() -> Application {
    routed()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "postgres")
        .with_env("DATABASE_URL", database_url("lamport_workbench_test"))
        .refresh_database()
        .create()
}

/// Asks `path` to define the course `rust-101`, as `student` if given.
async fn define(app: &Application, path: &str, student: Option<&str>) -> TestResponse {
    let request = app.post(path).json(json!({ "course": "rust-101", "capacity": 2 }));
    match student {
        Some(student) => request.token(token(student)).await,
        None => request.await,
    }
}

/// Returns every event of the default context.
async fn events(app: &Application) -> Vec<StoredEvent> {
    app.resolve::<Store>()
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap()
        .events
}

/// Returns who each event of the default context was appended by.
async fn actors(app: &Application) -> Vec<Option<String>> {
    let events = events(app).await;
    events
        .iter()
        .map(|event| event.metadata.actor.as_ref().map(ToString::to_string))
        .collect()
}

/// Returns the message of the error `response` was rendered for.
fn refusal(response: &TestResponse) -> String {
    response.error().map(ToString::to_string).unwrap_or_default()
}

async fn a_route_without_lamports_middleware_runs_no_command(app: Application) {
    let response = define(&app, "/api/bare/courses", Some("ada")).await;

    response.assert_status(500);
    let refusal = refusal(&response);
    assert!(
        refusal.contains("lamport::http::Record") && refusal.contains("lamport::http::Anonymous"),
        "{refusal}"
    );
    assert_eq!(events(&app).await.len(), 0);
}

async fn a_route_without_lamports_middleware_submits_no_command(app: Application) {
    define(&app, "/api/courses", None).await.assert_created();

    let response = app
        .post("/api/unrecorded/courses/rust-101/subscriptions")
        .token(token("ada"))
        .header("Idempotency-Key", "req-1")
        .await;

    response.assert_status(500);
    let refusal = refusal(&response);
    assert!(refusal.contains("lamport::http::Record"), "{refusal}");
    assert_eq!(lamport::work().await, Ok(None), "nothing waits in the inbox");
}

async fn record_before_the_guard_fails_the_request_and_names_the_order(app: Application) {
    let response = define(&app, "/api/misordered/courses", Some("ada")).await;

    response.assert_status(500);
    let refusal = refusal(&response);
    assert!(
        refusal.contains("lamport::http::Record") && refusal.contains("after the middleware that authenticates"),
        "{refusal}"
    );
    assert_eq!(events(&app).await.len(), 0);
}

async fn record_fails_a_request_without_a_user_unless_guests_may_pass(app: Application) {
    let guest = define(&app, "/api/students/courses", None).await;

    guest.assert_status(500);
    let refusal = refusal(&guest);
    assert!(
        refusal.contains("found no user") && refusal.contains("or_anonymous"),
        "{refusal}"
    );
    assert_eq!(events(&app).await.len(), 0);
    define(&app, "/api/students/courses", Some("ada"))
        .await
        .assert_created();
    assert_eq!(actors(&app).await, [Some("ada".to_owned())]);
}

async fn a_guest_who_may_pass_is_recorded_as_anonymous(app: Application) {
    define(&app, "/api/courses", None).await.assert_created();

    assert_eq!(actors(&app).await, [None]);
}

async fn a_route_without_a_guard_is_recorded_as_anonymous(app: Application) {
    let response = app
        .post("/api/open/courses")
        .token(token("ada"))
        .header("x-request-id", "req-7")
        .json(json!({ "course": "rust-101", "capacity": 2 }))
        .await;

    response.assert_created();
    let events = events(&app).await;
    let recorded: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.metadata.actor.as_ref().map(ToString::to_string),
                event.metadata.correlation.as_ref().map(ToString::to_string),
            )
        })
        .collect();
    assert_eq!(recorded, [(None, Some("req-7".to_owned()))]);
}

async fn a_console_command_runs_a_command_without_being_asked(app: Application) {
    app.command("identity:define rust-101").await.assert_successful();

    assert_eq!(actors(&app).await, [None]);
}

async fn a_workers_attempt_runs_as_the_student_who_submitted_it(app: Application) {
    define(&app, "/api/courses", None).await.assert_created();
    app.post("/api/courses/rust-101/subscriptions")
        .token(token("ada"))
        .header("Idempotency-Key", "req-1")
        .await
        .assert_accepted();

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(worked.settled, Some(lamport::CommandStatus::Done));
    assert_eq!(actors(&app).await, [None, Some("ada".to_owned())]);
}

async fn a_job_runs_commands_as_the_request_that_dispatched_it(app: Application) {
    app.post("/api/jobs/rust-101")
        .token(token("ada"))
        .await
        .assert_accepted();
    app.post("/api/jobs/rust-102").await.assert_accepted();

    assert_eq!(actors(&app).await, [Some("ada".to_owned()), None]);
}

async fn a_job_of_a_request_nobody_recorded_runs_no_command(app: Application) {
    let response = app.post("/api/bare/jobs/rust-101").token(token("ada")).await;

    response.assert_status(500);
    let refusal = refusal(&response);
    assert!(refusal.contains("lamport::http::Record"), "{refusal}");
    assert_eq!(events(&app).await.len(), 0);
}
