//! Helpers shared by the test suites.

pub mod committed;

use lamport::{ContextName, ContextTables, Criterion, EventName, NewEvent, Payload, Store, Tag};

/// Returns an event named `name`, tagged with each `key`=`value` pair, with an empty payload.
pub fn event(name: &str, tags: &[(&str, &str)]) -> NewEvent {
    NewEvent {
        name: EventName::new(name).unwrap(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
        payload: Payload::from_json("{}").unwrap(),
        personal: Vec::new(),
        personal_tags: Vec::new(),
    }
}

/// Returns a criterion selecting events with all the `key`=`value` tags.
pub fn tagged(tags: &[(&str, &str)]) -> Criterion {
    Criterion {
        names: Vec::new(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
    }
}

/// How long a test of waking waits for a notification to do its work.
///
/// It is half the 30 seconds that the wake tick, and `lamport:work` as these tests run it, wait
/// when no notification comes, so what happens within it happened because of one. It says nothing
/// of how fast a wake is: on a server that other tests keep busy, a woken worker takes seconds.
pub const WOKEN_WITHIN: std::time::Duration = std::time::Duration::from_secs(15);

laravel::db::migrations!(fn migrations = "tests/database/migrations");

/// Returns the test application: the package's migrations on a `PostgreSQL` test database.
///
/// The server is `LAMPORT_TEST_DATABASE_URL`, by default the one of `compose.yaml`, on `127.0.0.1:5433`. Each
/// test borrows a copy of the database and never commits.
pub fn configure() -> laravel::foundation::ApplicationBuilder {
    let url = database_url("lamport_test");
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", url)
        .with_migrations(migrations())
        .refresh_database()
}

/// Returns a booted-on-demand test application, for `#[laravel::test(app = support::create)]`.
pub fn create() -> laravel::Application {
    configure().create()
}

/// Returns a test application without a database, for tests of the memory engine.
pub fn bare() -> laravel::Application {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .create()
}

/// Returns a store on `PostgreSQL` with the contexts the test migrations create: the default
/// context and `billing`.
pub fn postgres() -> Store {
    let billing = ContextName::new("billing").unwrap();
    Store::postgres([
        (
            ContextName::default(),
            ContextTables::new(&ContextName::default()).unwrap(),
        ),
        (billing.clone(), ContextTables::new(&billing).unwrap()),
    ])
    .unwrap()
}

/// Returns the URL of the database `name` on the test server.
pub fn database_url(name: &str) -> String {
    let server = std::env::var("LAMPORT_TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:password@127.0.0.1:5433/lamport_test".to_owned());
    let (server, _) = server.rsplit_once('/').unwrap();
    format!("{server}/{name}")
}

/// Returns a test application whose default connection is the server's `postgres` database,
/// without `refresh_database`, so that what tests write commits.
pub fn committing() -> laravel::Application {
    committing_config().create()
}

/// Returns the builder of [`committing`], for a test that adds to it.
pub fn committing_config() -> laravel::foundation::ApplicationBuilder {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database_url("postgres"))
}

/// The metrics recorded in this process, from [`recording`].
pub struct Recorded(&'static metrics_util::debugging::Snapshotter);

/// Installs a recorder for the whole process, once, and returns what it records.
///
/// A test calls it before it acts, since what is recorded before is lost. nextest runs each
/// test in a process of its own, so a test sees only its own metrics.
pub fn recording() -> Recorded {
    use metrics_util::debugging::{DebuggingRecorder, Snapshotter};

    static SNAPSHOTTER: std::sync::OnceLock<Snapshotter> = std::sync::OnceLock::new();
    Recorded(SNAPSHOTTER.get_or_init(|| {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        recorder.install().unwrap();
        snapshotter
    }))
}

impl Recorded {
    /// Returns what was recorded since the last snapshot: taking one resets the values.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot(self.0.snapshot().into_vec())
    }
}

/// The metrics recorded up to a moment, from [`Recorded::snapshot`].
pub struct Snapshot(
    Vec<(
        metrics_util::CompositeKey,
        Option<metrics::Unit>,
        Option<metrics::SharedString>,
        metrics_util::debugging::DebugValue,
    )>,
);

impl Snapshot {
    /// Returns the value of the metric `name` with exactly `labels`: a counter's or gauge's
    /// value, or how many values a histogram recorded.
    #[expect(clippy::cast_precision_loss, reason = "a test records a few values")]
    pub fn get(&self, name: &str, labels: &[(&str, &str)]) -> Option<f64> {
        use metrics_util::debugging::DebugValue;

        let mut wanted: Vec<(String, String)> =
            labels.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        wanted.sort();
        self.0.iter().find_map(|(key, _, _, value)| {
            let key = key.key();
            let mut found: Vec<(String, String)> = key
                .labels()
                .map(|label| (label.key().to_owned(), label.value().to_owned()))
                .collect();
            found.sort();
            (key.name() == name && found == wanted).then(|| match value {
                DebugValue::Counter(count) => *count as f64,
                DebugValue::Gauge(value) => value.into_inner(),
                DebugValue::Histogram(values) => values.len() as f64,
            })
        })
    }
}

/// What this process logged as an error, from [`logging`].
#[derive(Clone, Default)]
pub struct Logged(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// Records what the whole process logs as an error from now on, and returns it.
///
/// nextest runs each test in a process of its own, so a test sees only its own log.
pub fn logging() -> Logged {
    let logged = Logged::default();
    tracing::subscriber::set_global_default(logged.clone()).unwrap();
    logged
}

impl Logged {
    /// Returns the lines logged, each the message and the fields, after `[in a span]` if it was
    /// logged in one.
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl tracing::Subscriber for Logged {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_span() || *metadata.level() == tracing::Level::ERROR
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                if field.name() == "message" {
                    self.0.insert_str(0, &format!("{value:?}"));
                } else {
                    let _ = write!(self.0, " {}={value:?}", field.name());
                }
            }
        }
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        if !event.is_root() {
            fields.0.insert_str(0, "[in a span] ");
        }
        self.0.lock().unwrap().push(fields.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}
