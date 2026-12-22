//! The trace each event records, as Laravel exports it.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use lamport::config::Lamport;
use lamport::{
    Append, ContextName, Criterion, Decider, Error, Events, LamportServiceProvider, Position, RegistersCommands,
    RegistersProcessors, Store, StoredEvent, TraceParent, Worked,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use opentelemetry::Value;
use opentelemetry::trace::{SpanKind, Status};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

use crate::courses::{defined, subscribe};
use crate::idle::Roster;

/// The trace a client's request is part of.
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
/// The client's span, which sends the request.
const CALLER: &str = "00f067aa0ba902b7";

/// What the process's application exported; nextest gives each test a process of its own.
pub static EXPORTED: LazyLock<InMemorySpanExporter> = LazyLock::new(InMemorySpanExporter::default);

/// The note of the [`Wait`] whose first attempt fails.
const FAILS_ONCE: &str = "secret: fails once";
/// The note of the [`Wait`] that is refused.
const REFUSED: &str = "secret: refused";

/// Puts a student on the waiting list, durably, as its note says.
#[derive(lamport::Command)]
struct Wait {
    note: String,
}

impl Decider for Wait {
    const NAME: &'static str = "Wait";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        static FAILED: AtomicBool = AtomicBool::new(false);
        if self.note == FAILS_ONCE && !FAILED.swap(true, Ordering::Relaxed) {
            return Err(Error::Invalid(format!("no course matches `{}`", self.note)));
        }
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        if self.note == REFUSED {
            return Err(format!("the list is closed to `{}`", self.note));
        }
        Ok(Events::one(&defined("c1", 5)))
    }
}

/// Subscribes `s1` to the course.
async fn subscribing() -> laravel::Result<StatusCode> {
    lamport::execute(subscribe("s1")).await?;
    Ok(StatusCode::CREATED)
}

/// Submits the durable command `Wait` with the body as its note.
async fn waiting(note: String) -> laravel::Result<StatusCode> {
    lamport::submit(Wait { note }, "key-1").await?;
    Ok(StatusCode::ACCEPTED)
}

/// Adds Lamport to `builder`, with a route that runs a command, one that submits a durable one, and
/// the context `billing`, whose tables the test migrations create.
pub fn installed(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.lamport_commands().add_command::<Wait>();
            app.lamport_processors().add(Roster);
        })
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing");
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                // The routes have no guard.
                route.middleware(lamport::http::Anonymous).group(|route| {
                    route.post("/subscribe", subscribing);
                    route.post("/wait", waiting);
                });
            });
        })
}

/// Has Laravel export the traces of `builder`'s application to [`EXPORTED`].
pub fn exporting(builder: ApplicationBuilder) -> Application {
    builder
        .with_logging(move |logging, _| {
            let provider = SdkTracerProvider::builder().with_simple_exporter(EXPORTED.clone());
            logging.tracer_provider(provider.build());
        })
        .create()
}

/// Returns a builder of an application that keeps events in memory.
fn memory() -> ApplicationBuilder {
    let builder = Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"));
    installed(builder).with_env("LAMPORT_STORE", "memory")
}

/// Returns an application on the memory engine, with Laravel exporting its traces.
pub fn in_memory() -> Application {
    exporting(memory())
}

/// Returns an application on the memory engine, with Laravel exporting no traces.
fn untraced() -> Application {
    memory().create()
}

/// Returns every span exported so far.
pub fn exported() -> Vec<SpanData> {
    EXPORTED.get_finished_spans().unwrap()
}

/// Sends the request, part of the client's trace if it has `traceparent`, and returns the trace
/// the event it appends records.
async fn trace_of_a_request(app: &Application, traceparent: Option<&str>) -> Option<TraceParent> {
    let store = app.resolve::<Store>().await;
    let course = Append {
        events: Events::one(&defined("c1", 5)).into_new_events().unwrap(),
        ..Append::default()
    };
    store.append(&ContextName::default(), &course).await.unwrap();

    let mut request = app.post("/api/subscribe");
    if let Some(traceparent) = traceparent {
        request = request.header("traceparent", traceparent);
    }
    request.await.assert_status(201);

    let read = store.read(&ContextName::default(), &[], Position::ZERO, None).await;
    let mut events = read.unwrap().events;
    assert_eq!(events.len(), 2);
    events.pop().unwrap().metadata.trace
}

/// Returns `span` as the trace parent of what it did.
fn parent(span: &SpanData) -> TraceParent {
    let context = &span.span_context;
    let sampled = u8::from(context.is_sampled());
    TraceParent::new(format!("00-{}-{}-{sampled:02x}", context.trace_id(), context.span_id())).unwrap()
}

/// The spans named `name`.
pub fn named<'a>(spans: &'a [SpanData], name: &str) -> Vec<&'a SpanData> {
    spans.iter().filter(|span| span.name == name).collect()
}

#[laravel::test(app = in_memory)]
async fn an_event_records_the_span_that_appended_it_in_the_trace_of_its_request(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");

    let recorded = trace_of_a_request(&app, None).await;

    let spans = exported();
    let [command] = named(&spans, "lamport.execute")[..] else {
        panic!("expected one span of the command: {spans:#?}");
    };
    let [request] = named(&spans, "POST /api/subscribe")[..] else {
        panic!("expected one span of the request: {spans:#?}");
    };
    assert_eq!(recorded, Some(parent(command)));
    assert_eq!(command.span_context.trace_id(), request.span_context.trace_id());
}

#[laravel::test(app = in_memory)]
async fn an_event_records_the_trace_the_client_sent(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-01"))).await;

    let spans = exported();
    let [command] = named(&spans, "lamport.execute")[..] else {
        panic!("expected one span of the command: {spans:#?}");
    };
    assert_eq!(command.span_context.trace_id().to_string(), TRACE);
    assert_eq!(recorded, Some(parent(command)));
}

/// The client's tool did not keep the trace, so Laravel exports none of it.
#[laravel::test(app = in_memory)]
async fn an_event_records_a_trace_that_is_not_sampled(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-00"))).await;

    let recorded = recorded.expect("a trace").to_string();
    assert!(recorded.starts_with(&format!("00-{TRACE}-")), "{recorded}");
    assert!(recorded.ends_with("-00"), "{recorded}");
    let spans = exported();
    let of_the_client = spans
        .iter()
        .filter(|span| span.span_context.trace_id().to_string() == TRACE);
    assert_eq!(of_the_client.count(), 0);
}

#[laravel::test(app = untraced)]
async fn an_event_has_no_trace_while_laravel_exports_none(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-01"))).await;

    assert_eq!(recorded, None);
}

/// Returns what `span` exports as its attribute `key`.
pub fn attribute(span: &SpanData, key: &str) -> Option<Value> {
    let found = span.attributes.iter().find(|attribute| attribute.key.as_str() == key);
    found.map(|attribute| attribute.value.clone())
}

/// Submits `Wait` with `note` in a request of the client's trace.
async fn wait(app: &Application, note: &str) {
    wait_with(app, "vendor=abc", note).await;
}

/// Submits `Wait` as [`wait`] does, with the client's `tracestate`.
async fn wait_with(app: &Application, state: &str, note: &str) {
    app.post("/api/wait")
        .header("traceparent", format!("00-{TRACE}-{CALLER}-01"))
        .header("tracestate", state)
        .body(note.to_owned())
        .await
        .assert_status(202);
}

/// Runs one attempt, as a worker does: outside the request, and in no trace.
async fn attempt(app: &Application) -> Worked {
    app.scope(async || lamport::work().await.unwrap().expect("a command to work"))
        .await
}

/// A durable command's attempts are spans beneath the request that submitted it, however long
/// after it a worker runs them, and its event records the attempt that appended it.
async fn each_attempt_continues_the_trace_of_the_request_that_submitted_its_command(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    app.travel_to("2026-12-14T09:00:00Z".parse::<Timestamp>().unwrap());

    wait(&app, FAILS_ONCE).await;
    attempt(&app).await;
    app.travel_to("2026-12-14T09:00:10Z".parse::<Timestamp>().unwrap());
    attempt(&app).await;

    let spans = exported();
    let [request] = named(&spans, "POST /api/wait")[..] else {
        panic!("expected one span of the request: {spans:#?}");
    };
    let [failed, done] = named(&spans, "Wait")[..] else {
        panic!("expected two spans named after the command: {spans:#?}");
    };
    for attempt in [failed, done] {
        assert_eq!(attempt.span_context.trace_id().to_string(), TRACE);
        assert_eq!(attempt.parent_span_id, request.span_context.span_id());
        assert_eq!(attempt.span_context.trace_state().header(), "vendor=abc");
    }
    assert!(
        spans
            .iter()
            .all(|span| span.span_context.trace_id().to_string() == TRACE),
        "a worker exports its attempts, not how it looks for commands: {spans:#?}"
    );
    let store = app.resolve::<Store>().await;
    let read = store.read(&ContextName::default(), &[], Position::ZERO, None).await;
    let events = read.unwrap().events;
    let [event] = events.as_slice() else {
        panic!("expected one event: {events:?}");
    };
    let executed = named(&spans, "lamport.execute");
    let last = executed.last().expect("the command ran");
    assert_eq!(last.span_context.trace_id().to_string(), TRACE);
    assert_eq!(event.metadata.trace, Some(parent(last)));
}

/// An attempt's span says what Laravel's span of a job says, and that the attempt failed, but
/// nothing of the command's payload, which the error quotes.
async fn an_attempts_span_says_what_a_jobs_does_and_why_it_failed_without_the_payload(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    app.travel_to("2026-12-14T09:00:00Z".parse::<Timestamp>().unwrap());

    wait(&app, FAILS_ONCE).await;
    attempt(&app).await;
    app.travel_to("2026-12-14T09:00:10Z".parse::<Timestamp>().unwrap());
    let worked = attempt(&app).await;

    let spans = exported();
    let [failed, done] = named(&spans, "Wait")[..] else {
        panic!("expected two spans named after the command: {spans:#?}");
    };
    for (span, attempt) in [(failed, "1"), (done, "2")] {
        assert_eq!(span.span_kind, SpanKind::Consumer);
        for (key, value) in [
            ("attempt", Value::from(attempt)),
            ("messaging.system", Value::from("lamport")),
            ("messaging.operation.name", Value::from("process")),
            ("messaging.operation.type", Value::from("process")),
            ("messaging.destination.name", Value::from("lamport")),
            ("messaging.message.id", Value::from(worked.id.to_string())),
        ] {
            assert_eq!(attribute(span, key), Some(value), "{key}");
        }
    }
    assert_eq!(failed.status, Status::error(""));
    assert_eq!(attribute(failed, "error.type"), Some(Value::from("invalid")));
    assert_eq!(done.status, Status::Unset);
    assert_eq!(attribute(done, "error.type"), None);
    assert!(!format!("{spans:?}").contains("secret"), "{spans:#?}");
}

/// Submits `Wait` with the client's `tracestate`, and returns the one its attempt carries on in the
/// client's trace.
async fn carried(app: &Application, state: &str) -> String {
    wait_with(app, state, "a note").await;
    attempt(app).await;

    let spans = exported();
    let [attempt] = named(&spans, "Wait")[..] else {
        panic!("expected one span named after the command: {spans:#?}");
    };
    assert_eq!(attempt.span_context.trace_id().to_string(), TRACE);
    attempt.span_context.trace_state().header()
}

#[laravel::test(app = in_memory)]
async fn an_attempt_carries_a_trace_state_of_512_bytes(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    let longest = format!("a={},b={}", "x".repeat(253), "y".repeat(254));
    assert_eq!(longest.len(), 512);

    assert_eq!(carried(&app, &longest).await, longest);
}

/// The client writes it, and the inbox would keep it with the command, however long.
#[laravel::test(app = in_memory)]
async fn an_attempt_leaves_out_a_longer_trace_state_and_continues_the_trace(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    let too_long = format!("a={},b={}", "x".repeat(253), "y".repeat(255));

    assert_eq!(carried(&app, &too_long).await, "");
}

/// The command ran and said no, as a request answered with a `422` does, which fails no span.
async fn a_refused_command_does_not_fail_its_span(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");

    wait(&app, REFUSED).await;
    attempt(&app).await;

    let spans = exported();
    let [refused] = named(&spans, "Wait")[..] else {
        panic!("expected one span named after the command: {spans:#?}");
    };
    assert_eq!(refused.status, Status::Unset);
    assert!(!format!("{spans:?}").contains("secret"), "{spans:#?}");
}

#[laravel::test(app = in_memory)]
async fn a_memory_attempt_continues_the_trace_of_the_request_that_submitted_its_command(app: Application) {
    each_attempt_continues_the_trace_of_the_request_that_submitted_its_command(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_attempts_span_says_what_a_jobs_does_and_why_it_failed_without_the_payload(app: Application) {
    an_attempts_span_says_what_a_jobs_does_and_why_it_failed_without_the_payload(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_command_refused_does_not_fail_its_span(app: Application) {
    a_refused_command_does_not_fail_its_span(app).await;
}

pub mod slow {
    use laravel::testing::prelude::*;

    use crate::support::configure;

    pub fn on_postgres() -> Application {
        super::exporting(super::installed(configure()))
    }

    #[laravel::test(app = on_postgres)]
    async fn each_attempt_continues_the_trace_of_the_request_that_submitted_its_command(app: Application) {
        super::each_attempt_continues_the_trace_of_the_request_that_submitted_its_command(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn an_attempts_span_says_what_a_jobs_does_and_why_it_failed_without_the_payload(app: Application) {
        super::an_attempts_span_says_what_a_jobs_does_and_why_it_failed_without_the_payload(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_refused_command_does_not_fail_its_span(app: Application) {
        super::a_refused_command_does_not_fail_its_span(app).await;
    }
}
