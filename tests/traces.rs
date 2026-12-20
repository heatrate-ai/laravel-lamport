//! The trace each event records, as Laravel exports it.

use lamport::{Append, ContextName, Events, LamportServiceProvider, Position, Store, TraceParent};
use laravel::foundation::{ApplicationBuilder, LogGuard};
use laravel::testing::prelude::*;
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider, SpanData};

use crate::courses::{defined, subscribe};

/// The trace a client's request is part of.
const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
/// The client's span, which sends the request.
const CALLER: &str = "00f067aa0ba902b7";

/// Subscribes `s1` to the course.
async fn subscribing() -> laravel::Result<StatusCode> {
    lamport::execute(subscribe("s1")).await?;
    Ok(StatusCode::CREATED)
}

/// Returns an application with a route that runs a command, keeping events in memory.
fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.api(|route| {
                route.post("/subscribe", subscribing);
            });
        })
}

/// Returns the application with Laravel exporting its traces, what it exports, and the guard whose
/// drop ends the export and empties the exporter.
fn exporting() -> (Application, InMemorySpanExporter, LogGuard) {
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    let app = configure()
        .with_logging(move |logging, _| {
            logging.tracer_provider(provider);
        })
        .create();
    let logs = app.init_logging().expect("the logger installs");
    (app, exporter, logs)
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
fn named<'a>(spans: &'a [SpanData], name: &str) -> Vec<&'a SpanData> {
    spans.iter().filter(|span| span.name == name).collect()
}

#[tokio::test]
async fn an_event_records_the_span_that_appended_it_in_the_trace_of_its_request() {
    let (app, exporter, _logs) = exporting();

    let recorded = trace_of_a_request(&app, None).await;

    let spans = exporter.get_finished_spans().unwrap();
    let [command] = named(&spans, "lamport.execute")[..] else {
        panic!("expected one span of the command: {spans:#?}");
    };
    let [request] = named(&spans, "POST /api/subscribe")[..] else {
        panic!("expected one span of the request: {spans:#?}");
    };
    assert_eq!(recorded, Some(parent(command)));
    assert_eq!(command.span_context.trace_id(), request.span_context.trace_id());
}

#[tokio::test]
async fn an_event_records_the_trace_the_client_sent() {
    let (app, exporter, _logs) = exporting();

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-01"))).await;

    let spans = exporter.get_finished_spans().unwrap();
    let [command] = named(&spans, "lamport.execute")[..] else {
        panic!("expected one span of the command: {spans:#?}");
    };
    assert_eq!(command.span_context.trace_id().to_string(), TRACE);
    assert_eq!(recorded, Some(parent(command)));
}

/// The client's tool did not keep the trace, so Laravel exports none of it.
#[tokio::test]
async fn an_event_records_a_trace_that_is_not_sampled() {
    let (app, exporter, _logs) = exporting();

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-00"))).await;

    let recorded = recorded.expect("a trace").to_string();
    assert!(recorded.starts_with(&format!("00-{TRACE}-")), "{recorded}");
    assert!(recorded.ends_with("-00"), "{recorded}");
    let spans = exporter.get_finished_spans().unwrap();
    let of_the_client = spans
        .iter()
        .filter(|span| span.span_context.trace_id().to_string() == TRACE);
    assert_eq!(of_the_client.count(), 0);
}

#[tokio::test]
async fn an_event_has_no_trace_while_laravel_exports_none() {
    let app = configure().create();
    let _logs = app.init_logging().expect("the logger installs");

    let recorded = trace_of_a_request(&app, Some(&format!("00-{TRACE}-{CALLER}-01"))).await;

    assert_eq!(recorded, None);
}
