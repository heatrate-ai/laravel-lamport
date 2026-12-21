//! What a worker exports while it has nothing to do: nothing. Its polling would otherwise bury the
//! traces of requests and commands.

use lamport::{Append, ContextName, Criterion, Events, Processor, Store, StoredEvent};
use laravel::testing::prelude::*;
use opentelemetry::trace::Status;

use crate::courses::defined;
use crate::traces::{EXPORTED, exported, in_memory, named};

/// The course [`Roster`] can't apply, which its error quotes.
const BROKEN: &str = "secret-course";

/// Reads every event, in a span of its own, and fails on those of [`BROKEN`].
pub struct Roster;

impl Processor for Roster {
    const NAME: &'static str = "Roster";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        tracing::info_span!("apply one event").in_scope(|| {
            if event.payload.as_json().contains(BROKEN) {
                return Err(laravel::Error::msg(format!("no room in `{BROKEN}`")));
            }
            Ok(())
        })
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Appends the event that defines `course`.
async fn define(app: &Application, course: &str) {
    let append = Append {
        events: Events::one(&defined(course, 5)).into_new_events().unwrap(),
        ..Append::default()
    };
    let store = app.resolve::<Store>().await;
    app.scope(async || store.append(&ContextName::default(), &append).await.unwrap())
        .await;
}

/// Runs the event processors, and returns the spans that exports.
async fn process(app: &Application) -> Vec<opentelemetry_sdk::trace::SpanData> {
    EXPORTED.reset();
    app.scope(async || lamport::process().await.unwrap()).await;
    exported()
}

async fn a_worker_exports_nothing_for_an_empty_inbox(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    app.boot().await.unwrap();
    EXPORTED.reset();

    app.command("lamport:work --stop-when-empty").await.assert_successful();

    let spans = exported();
    assert!(spans.is_empty(), "{spans:#?}");
}

/// A batch that has events is one span, named after its processor, with what it applied beneath.
async fn a_processor_exports_the_batches_that_have_events(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    define(&app, "c1").await;

    let spans = process(&app).await;

    let [batch] = named(&spans, "Roster")[..] else {
        panic!("expected one span named after the processor: {spans:#?}");
    };
    let [applied] = named(&spans, "apply one event")[..] else {
        panic!("expected one applied event: {spans:#?}");
    };
    assert_eq!(applied.parent_span_id, batch.span_context.span_id());
    assert_eq!(batch.status, Status::Unset);
    assert_eq!(spans.len(), 2, "{spans:#?}");

    let spans = process(&app).await;

    assert!(spans.is_empty(), "it has caught up: {spans:#?}");
}

async fn a_batch_that_fails_marks_its_span_failed_without_the_errors_message(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    define(&app, BROKEN).await;

    let spans = process(&app).await;

    let [batch] = named(&spans, "Roster")[..] else {
        panic!("expected one span named after the processor: {spans:#?}");
    };
    assert_eq!(batch.status, Status::error(""));
    assert!(!format!("{spans:?}").contains(BROKEN), "{spans:#?}");
}

#[laravel::test(app = in_memory)]
async fn a_memory_worker_exports_nothing_for_an_empty_inbox(app: Application) {
    a_worker_exports_nothing_for_an_empty_inbox(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_processor_exports_the_batches_that_have_events(app: Application) {
    a_processor_exports_the_batches_that_have_events(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_batch_that_fails_marks_its_span_failed_without_the_errors_message(app: Application) {
    a_batch_that_fails_marks_its_span_failed_without_the_errors_message(app).await;
}

mod slow {
    use laravel::testing::prelude::*;
    use opentelemetry::trace::Status;

    use super::{BROKEN, define};
    use crate::traces::slow::on_postgres;
    use crate::traces::{EXPORTED, exported, named};

    #[laravel::test(app = on_postgres)]
    async fn a_worker_exports_nothing_for_an_empty_inbox(app: Application) {
        super::a_worker_exports_nothing_for_an_empty_inbox(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_processor_exports_the_batches_that_have_events(app: Application) {
        super::a_processor_exports_the_batches_that_have_events(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_batch_that_fails_marks_its_span_failed_without_the_errors_message(app: Application) {
        super::a_batch_that_fails_marks_its_span_failed_without_the_errors_message(app).await;
    }

    /// A worker whose contexts listen on the server's own database: the test's copy is out of the
    /// listening connection's reach.
    fn listening() -> Application {
        crate::traces::exporting(
            crate::traces::installed(crate::support::configure())
                .with_env("LAMPORT_LISTEN_URL", crate::support::database_url("postgres"))
                .with_env("LAMPORT_BILLING_LISTEN_URL", crate::support::database_url("postgres")),
        )
    }

    /// The tick that waits for notifications exports its own spans, and nothing while it waits,
    /// though it looks once a second whether the worker is stopping.
    #[laravel::test(app = listening)]
    async fn a_queue_worker_waiting_to_wake_exports_nothing_beneath_its_tick(app: Application) {
        let _logs = app.init_logging().expect("the logger installs");
        app.boot().await.unwrap();
        // The first run opens the connection and catches up.
        app.tick("lamport:wake").await.unwrap();
        EXPORTED.reset();

        // Other tests' notifications may end a run, so the worker runs the tick again, as it does.
        let waited = laravel::task::timeout(std::time::Duration::from_millis(2500), async {
            loop {
                app.tick("lamport:wake").await.unwrap();
            }
        })
        .await;

        assert!(waited.is_err(), "the tick kept running");
        let names: Vec<_> = exported().into_iter().map(|span| span.name).collect();
        assert!(
            names.iter().all(|name| name == "lamport:wake"),
            "only the tick's own span: {names:?}"
        );
    }

    /// Laravel exports a span for each tick, which Lamport can't turn off; nothing is beneath it.
    #[laravel::test(app = on_postgres)]
    async fn an_idle_queue_worker_exports_only_laravels_spans_of_its_ticks(app: Application) {
        let _logs = app.init_logging().expect("the logger installs");
        app.boot().await.unwrap();
        EXPORTED.reset();

        for tick in ["lamport:work", "lamport:process", "lamport:measure"] {
            app.tick(tick).await.unwrap();
        }

        let names: Vec<_> = exported().into_iter().map(|span| span.name).collect();
        assert_eq!(names, ["lamport:work", "lamport:process", "lamport:measure"]);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_batch_is_beneath_the_tick_that_ran_it(app: Application) {
        let _logs = app.init_logging().expect("the logger installs");
        define(&app, "c1").await;

        app.tick("lamport:process").await.unwrap();

        let spans = exported();
        let [tick] = named(&spans, "lamport:process")[..] else {
            panic!("expected one span of the tick: {spans:#?}");
        };
        let [batch] = named(&spans, "Roster")[..] else {
            panic!("expected one span named after the processor: {spans:#?}");
        };
        assert_eq!(batch.parent_span_id, tick.span_context.span_id());
    }

    /// The tick fails too, which Laravel exports with the text of the error the tick returns.
    #[laravel::test(app = on_postgres)]
    async fn a_batch_that_fails_fails_its_tick_without_the_errors_message(app: Application) {
        let _logs = app.init_logging().expect("the logger installs");
        define(&app, BROKEN).await;

        let failed = app.tick("lamport:process").await.unwrap_err();

        assert_eq!(failed.to_string(), "the processor `Roster` failed");
        let spans = exported();
        let [tick] = named(&spans, "lamport:process")[..] else {
            panic!("expected one span of the tick: {spans:#?}");
        };
        assert_eq!(tick.status, Status::error("the processor `Roster` failed"));
        assert!(
            !format!("{spans:?}").contains(BROKEN),
            "the log line of the failure isn't exported: {spans:#?}"
        );
    }
}
