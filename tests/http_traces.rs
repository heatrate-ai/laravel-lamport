//! The workbench's history while Laravel exports traces: which request's trace each event came from.

use std::sync::LazyLock;

use laravel::foundation::ApplicationBuilder;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

use crate::http_courses::{define, history, work};
use crate::support::database_url;
use crate::workbench;
use crate::workbench::auth::token;

/// What the process's workbench exported; nextest gives each test a process of its own.
static EXPORTED: LazyLock<InMemorySpanExporter> = LazyLock::new(InMemorySpanExporter::default);

/// The trace of the student's client when it subscribes at once.
const DIRECT: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
/// The trace of the student's client when it subscribes through the inbox.
const DURABLE: &str = "0af7651916cd43dd8448eb211c80319c";

/// Returns the workbench keeping its events in `store`, with Laravel exporting its traces.
fn exporting(store: &str) -> ApplicationBuilder {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", store)
        .with_logging(|logging, _| {
            let provider = SdkTracerProvider::builder().with_simple_exporter(EXPORTED.clone());
            logging.tracer_provider(provider.build());
        })
}

fn in_memory() -> Application {
    exporting("memory").create()
}

/// Subscribes a student in the client's trace `trace`, durably if there is a `key`.
async fn subscribe_in(app: &Application, trace: &str, student: &str, key: Option<&str>) -> TestResponse {
    let mut request = app
        .post("/api/courses/rust-101/subscriptions")
        .token(token(student))
        .header("traceparent", format!("00-{trace}-00f067aa0ba902b7-01"));
    if let Some(key) = key {
        request = request.header("Idempotency-Key", key);
    }
    request.await
}

async fn the_history_shows_the_trace_of_the_request_that_started_each_subscription(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    define(&app, "rust-101", 2).await.assert_created();
    subscribe_in(&app, DIRECT, "ada", None).await.assert_created();
    subscribe_in(&app, DURABLE, "grace", Some("key-1"))
        .await
        .assert_accepted();
    work(&app).await;

    let history = history(&app, "rust-101").await.assert_ok().json();

    let exported = EXPORTED.get_finished_spans().unwrap();
    for (event, trace) in [(1, DIRECT), (2, DURABLE)] {
        let recorded = history[event]["trace"].as_str().expect("a trace");
        let span = exported
            .iter()
            .find(|span| recorded.contains(&span.span_context.span_id().to_string()))
            .expect("the event names an exported span");
        assert!(recorded.starts_with(&format!("00-{trace}-")), "{recorded}");
        assert_eq!(span.span_context.trace_id().to_string(), trace);
    }
}

#[laravel::test(app = in_memory)]
async fn the_memory_history_shows_the_trace_of_the_request_that_started_each_subscription(app: Application) {
    the_history_shows_the_trace_of_the_request_that_started_each_subscription(app).await;
}

mod slow {
    use laravel::testing::prelude::*;

    use super::{database_url, exporting};

    fn on_postgres() -> Application {
        exporting("postgres")
            .with_env("DATABASE_URL", database_url("lamport_workbench_test"))
            .refresh_database()
            .create()
    }

    #[laravel::test(app = on_postgres)]
    async fn the_history_shows_the_trace_of_the_request_that_started_each_subscription(app: Application) {
        super::the_history_shows_the_trace_of_the_request_that_started_each_subscription(app).await;
    }
}
