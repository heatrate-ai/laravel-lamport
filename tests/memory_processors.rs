//! Event processors on the memory store, and `lamport::testing::{project, replay}`.

use std::collections::HashMap;
use std::sync::Mutex;

use lamport::{
    Append, Batch, ContextName, Criterion, EventName, LamportServiceProvider, Position, Processed, ProcessorName,
    Progress, RegistersProcessors, Replayed, Store, StoredEvent,
};
use laravel::testing::prelude::*;

use crate::support::{event, logging};

/// The read models of the test's processors: the students each one saw, by processor.
#[derive(Default)]
struct Seen(Mutex<HashMap<&'static str, Vec<String>>>);

impl Seen {
    fn of(&self, processor: &str) -> Vec<String> {
        self.0.lock().unwrap().get(processor).cloned().unwrap_or_default()
    }
}

/// Adds the student `event` is tagged with to `processor`'s read model.
async fn see(processor: &'static str, event: &StoredEvent) -> laravel::Result<()> {
    let student = event
        .tags
        .iter()
        .find(|tag| tag.key.as_str() == "student")
        .map(|tag| tag.value.as_str().to_owned())
        .unwrap_or_default();
    let seen = laravel::container::resolve::<Seen>().await?;
    seen.0.lock().unwrap().entry(processor).or_default().push(student);
    Ok(())
}

fn enrolled() -> lamport::Result<Vec<Criterion>> {
    Ok(vec![Criterion {
        names: vec![EventName::new("Enrolled")?],
        tags: Vec::new(),
    }])
}

/// Keeps the enrolled students.
struct Roster;

impl lamport::Processor for Roster {
    const NAME: &'static str = "Roster";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        see(Self::NAME, event).await
    }

    async fn reset(&self) -> laravel::Result<()> {
        laravel::container::resolve::<Seen>()
            .await?
            .0
            .lock()
            .unwrap()
            .remove(Self::NAME);
        Ok(())
    }
}

/// Keeps the enrolled students, but fails on `bob`.
struct Broken;

impl lamport::Processor for Broken {
    const NAME: &'static str = "Broken";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        see(Self::NAME, event).await?;
        if event.tags.iter().any(|tag| tag.value.as_str() == "bob") {
            return Err(laravel::Error::msg("bob does not fit"));
        }
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Panics on every event.
struct Panicking;

impl lamport::Processor for Panicking {
    const NAME: &'static str = "Panicking";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, _event: &StoredEvent) -> laravel::Result<()> {
        panic!("no room")
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Panics before it selects anything.
struct Undecided;

impl lamport::Processor for Undecided {
    const NAME: &'static str = "Undecided";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        panic!("no names")
    }

    async fn apply(&self, _event: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Never registered.
struct Waitlist;

impl lamport::Processor for Waitlist {
    const NAME: &'static str = "Waitlist";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, _event: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// An application on the memory store with `Roster` and `Broken`, and their read models.
fn in_memory() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Seen::default());
            app.lamport_processors().add(Broken).add(Roster);
        })
        .create()
}

/// Appends an `Enrolled` event to the default context for each of `students`.
async fn enroll(app: &Application, students: &[&str]) {
    let store = app.resolve::<Store>().await;
    store
        .append(
            &ContextName::default(),
            &Append {
                events: students
                    .iter()
                    .map(|student| event("Enrolled", &[("student", student)]))
                    .collect(),
                ..Append::default()
            },
        )
        .await
        .unwrap();
}

async fn seen(app: &Application, processor: &str) -> Vec<String> {
    app.resolve::<Seen>().await.of(processor)
}

fn advanced(processor: &str, from: u64, to: u64, applied: usize) -> Processed {
    Processed {
        processor: ProcessorName::new(processor).unwrap(),
        progress: Progress::Advanced {
            from: Position::new(from),
            to: Position::new(to),
            applied,
            parked: 0,
        },
    }
}

#[laravel::test(app = in_memory)]
async fn on_the_memory_store_processors_apply_new_events_and_a_failing_one_keeps_its_checkpoint(app: Application) {
    enroll(&app, &["ada", "bob"]).await;

    let first = lamport::process().await.unwrap();
    enroll(&app, &["cy"]).await;
    let second = lamport::process().await.unwrap();

    assert!(
        matches!(&first[0].progress, Progress::Failed { error } if error.contains("bob does not fit")),
        "{first:?}"
    );
    assert_eq!(first[1], advanced("Roster", 0, 2, 2));
    assert!(matches!(&second[0].progress, Progress::Failed { .. }), "{second:?}");
    assert_eq!(second[1], advanced("Roster", 2, 3, 1), "only the new event");
    assert_eq!(seen(&app, "Roster").await, ["ada", "bob", "cy"]);
    assert_eq!(
        seen(&app, "Broken").await,
        ["ada", "bob", "ada", "bob"],
        "the memory store keeps what a failed batch wrote, and retries it from the checkpoint"
    );
}

fn panicking() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Seen::default());
            app.lamport_processors().add(Panicking).add(Undecided).add(Roster);
        })
        .create()
}

#[laravel::test(app = panicking)]
async fn a_panic_in_a_processor_fails_it_alone(app: Application) {
    enroll(&app, &["ada"]).await;

    let processed = lamport::process().await.unwrap();

    for (processed, says) in processed.iter().zip(["it panicked: no room", "it panicked: no names"]) {
        assert!(
            matches!(&processed.progress, Progress::Failed { error } if error.contains(says)),
            "{processed:?}"
        );
    }
    assert_eq!(processed[2], advanced("Roster", 0, 1, 1));
}

/// Keeps the enrolled students, parking by student, but fails on `bob`.
struct Seats;

impl lamport::Processor for Seats {
    const NAME: &'static str = "Seats";
    const PARK_BY: Option<&'static str> = Some("student");

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        assert!(event.tags[0].value.as_str() != "bob", "bob does not fit");
        see(Self::NAME, event).await
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

fn parking() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Seen::default());
            app.lamport_processors().add(Seats);
        })
        .create()
}

#[laravel::test(app = parking)]
async fn on_the_memory_store_a_processor_parks_an_event_it_panics_on_and_goes_on(app: Application) {
    let logged = logging();
    enroll(&app, &["ada", "bob", "cy", "bob"]).await;

    let processed = lamport::process().await.unwrap();

    assert_eq!(
        processed[0].progress,
        Progress::Advanced {
            from: Position::ZERO,
            to: Position::new(4),
            applied: 2,
            parked: 2
        }
    );
    assert_eq!(seen(&app, "Seats").await, ["ada", "cy"]);
    assert_eq!(
        logged.lines(),
        [
            "an event processor failed to apply an event and parked it processor=Seats position=1 error=it panicked: bob does not fit"
        ]
    );
}

#[laravel::test(app = parking)]
async fn on_the_memory_store_lamport_parked_lists_the_failed_events_and_retry_parked_makes_them_due(app: Application) {
    enroll(&app, &["ada", "bob", "cy", "bob"]).await;
    lamport::process().await.unwrap();

    app.command("lamport:parked")
        .await
        .assert_successful()
        .assert_output_contains("Seats")
        .assert_output_contains("it panicked: bob does not fit");
    app.command("lamport:retry-parked Seats")
        .await
        .assert_successful()
        .assert_error_output_contains("1 failed event of `Seats` will be tried again at its next run.");
}

/// The first event of a context: `ada`'s enrollment.
async fn one_event(store: &Store) -> (ContextName, ProcessorName) {
    let context = ContextName::default();
    store
        .append(
            &context,
            &Append {
                events: vec![event("Enrolled", &[("student", "ada")])],
                ..Append::default()
            },
        )
        .await
        .unwrap();
    (context, ProcessorName::new("Roster").unwrap())
}

#[tokio::test]
async fn on_the_memory_store_one_task_at_a_time_applies_a_processors_events() {
    let store = Store::memory();
    let (context, processor) = one_event(&store).await;
    let (locked, released) = (tokio::sync::Notify::new(), tokio::sync::Notify::new());

    let first = store.process(&context, &processor, &[], 10, None, async |_| {
        locked.notify_one();
        released.notified().await;
        Ok::<_, String>(())
    });
    let second = async {
        locked.notified().await;
        let second = store
            .process(&context, &processor, &[], 10, None, async |_| Ok::<_, String>(()))
            .await;
        released.notify_one();
        second
    };
    let (first, second) = tokio::join!(first, second);

    assert_eq!(second, Ok(Batch::Busy));
    assert_eq!(
        first,
        Ok(Batch::Applied {
            from: Position::ZERO,
            to: Position::new(1),
            applied: 1,
            parked: Vec::new(),
            retried: Vec::new(),
            head: Position::new(1)
        })
    );
}

#[tokio::test]
async fn on_the_memory_store_a_rewind_waits_for_the_batch_applying_and_starts_the_processor_over() {
    let store = Store::memory();
    let (context, processor) = one_event(&store).await;
    let order = Mutex::new(Vec::new());
    let (locked, released) = (tokio::sync::Notify::new(), tokio::sync::Notify::new());

    let batch = store.process(&context, &processor, &[], 10, None, async |_| {
        locked.notify_one();
        released.notified().await;
        order.lock().unwrap().push("applied");
        Ok::<_, String>(())
    });
    let rewind = async {
        locked.notified().await;
        let rewind = store.rewind(&context, &processor, async || {
            order.lock().unwrap().push("reset");
            Ok::<_, String>(())
        });
        let releasing = async {
            tokio::task::yield_now().await;
            released.notify_one();
        };
        tokio::join!(rewind, releasing).0
    };
    let (batch, rewind) = tokio::join!(batch, rewind);
    let again = store
        .process(&context, &processor, &[], 10, None, async |_| Ok::<_, String>(()))
        .await;

    assert!(matches!(batch, Ok(Batch::Applied { .. })), "{batch:?}");
    assert_eq!(rewind, Ok(Ok(())));
    assert_eq!(
        *order.lock().unwrap(),
        ["applied", "reset"],
        "the rewind waited for the batch"
    );
    assert_eq!(
        again,
        Ok(Batch::Applied {
            from: Position::ZERO,
            to: Position::new(1),
            applied: 1,
            parked: Vec::new(),
            retried: Vec::new(),
            head: Position::new(1)
        }),
        "the processor starts over"
    );
}

#[tokio::test]
async fn on_the_memory_store_a_failed_reset_keeps_the_checkpoint() {
    let store = Store::memory();
    let (context, processor) = one_event(&store).await;
    store
        .process(&context, &processor, &[], 10, None, async |_| Ok::<_, String>(()))
        .await
        .unwrap();

    let rewind = store
        .rewind(&context, &processor, async || Err::<(), _>("in use"))
        .await;
    let again = store
        .process(&context, &processor, &[], 10, None, async |_| Ok::<_, String>(()))
        .await;

    assert_eq!(rewind, Ok(Err("in use")));
    assert_eq!(
        again,
        Ok(Batch::Applied {
            from: Position::new(1),
            to: Position::new(1),
            applied: 0,
            parked: Vec::new(),
            retried: Vec::new(),
            head: Position::new(1)
        })
    );
}

/// An application on the memory store with `Roster` only.
fn roster_only() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Seen::default());
            app.lamport_processors().add(Roster);
        })
        .create()
}

#[laravel::test(app = roster_only)]
async fn project_runs_a_processor_on_the_fake_until_it_is_caught_up_past_the_cap_of_one_run(app: Application) {
    let _lamport = lamport::testing::fake(&app);
    let students: Vec<String> = (0..10_050).map(|index| format!("s{index}")).collect();
    enroll(&app, &students.iter().map(String::as_str).collect::<Vec<_>>()).await;

    let projected = lamport::testing::project::<Roster>().await;

    assert_eq!(projected, advanced("Roster", 0, 10_050, 10_050));
    assert_eq!(seen(&app, "Roster").await, students);
}

#[laravel::test(app = roster_only)]
async fn replay_builds_a_read_model_again_from_the_first_event(app: Application) {
    enroll(&app, &["ada", "bob"]).await;
    lamport::testing::project::<Roster>().await;

    let replayed = lamport::testing::replay::<Roster>().await;

    assert_eq!(replayed, advanced("Roster", 0, 2, 2));
    assert_eq!(seen(&app, "Roster").await, ["ada", "bob"], "emptied, then built again");
}

#[laravel::test(app = roster_only)]
#[should_panic(expected = "the processor `Waitlist` is not registered")]
async fn project_panics_for_a_processor_that_is_not_registered(_app: Application) {
    lamport::testing::project::<Waitlist>().await;
}

#[laravel::test(app = in_memory)]
#[should_panic(expected = "the processor `Broken` failed: bob does not fit")]
async fn project_panics_when_the_processor_fails(app: Application) {
    enroll(&app, &["bob"]).await;

    lamport::testing::project::<Broken>().await;
}

#[laravel::test(app = parking)]
#[should_panic(
    expected = "the processor `Seats` parked events it failed to apply: the event at position 1 (`Enrolled`, 1 \
                waiting for it): it panicked: bob does not fit"
)]
async fn project_panics_when_the_processor_parks_an_event(app: Application) {
    enroll(&app, &["ada", "bob", "cy", "bob"]).await;

    lamport::testing::project::<Seats>().await;
}

#[laravel::test(app = parking)]
#[should_panic(
    expected = "the processor `Seats` parked events it failed to apply: the event at position 0 (`Enrolled`, 0 \
                waiting for it): it panicked: bob does not fit"
)]
async fn replay_panics_when_the_processor_parks_an_event(app: Application) {
    enroll(&app, &["bob", "ada"]).await;

    lamport::testing::replay::<Seats>().await;
}

#[laravel::test(app = in_memory)]
async fn lamport_replay_refuses_the_memory_store_and_leaves_the_read_model(app: Application) {
    enroll(&app, &["ada"]).await;
    lamport::process().await.unwrap();

    app.command("lamport:replay Roster")
        .await
        .assert_failed()
        .assert_error_output_contains("`lamport:replay` needs the PostgreSQL store");

    assert_eq!(seen(&app, "Roster").await, ["ada"], "the read model is untouched");
}

#[laravel::test(app = in_memory)]
async fn lamport_processors_refuses_the_memory_store(app: Application) {
    app.command("lamport:processors")
        .await
        .assert_failed()
        .assert_error_output_contains("`lamport:processors` needs the PostgreSQL store");
}

#[laravel::test(app = in_memory)]
async fn lamport_processors_on_the_memory_store_shows_each_processor_in_registration_order(app: Application) {
    enroll(&app, &["ada", "bob"]).await;
    lamport::process().await.unwrap();

    let states: Vec<(String, u64, u64)> = lamport::processors(None)
        .await
        .unwrap()
        .iter()
        .map(|state| {
            (
                state.processor.to_string(),
                state.status.position.value(),
                state.status.head.value(),
            )
        })
        .collect();

    assert_eq!(
        states,
        [("Broken".to_owned(), 0, 2), ("Roster".to_owned(), 2, 2)],
        "the broken one stays at the first event"
    );
}

/// Opens once, when `Gated` applies the last event of its first batch.
#[derive(Default)]
struct Gate(Mutex<Option<tokio::sync::oneshot::Sender<()>>>);

/// Applies nothing, but opens the `Gate` at `s99` and lets other tasks run before its batch
/// ends.
struct Gated;

impl lamport::Processor for Gated {
    const NAME: &'static str = "Gated";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        enrolled()
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        if event.tags.iter().any(|tag| tag.value.as_str() == "s99") {
            let gate = laravel::container::resolve::<Gate>().await?;
            let open = gate.0.lock().unwrap().take();
            if let Some(open) = open {
                open.send(()).unwrap();
                tokio::task::yield_now().await;
            }
        }
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

fn gated() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Gate::default());
            app.lamport_processors().add(Gated);
        })
        .create()
}

#[laravel::test(app = gated)]
async fn a_replay_another_task_takes_over_between_batches_is_reported_busy_not_caught_up(app: Application) {
    let students: Vec<String> = (0..150).map(|index| format!("s{index}")).collect();
    enroll(&app, &students.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let (open, opened) = tokio::sync::oneshot::channel();
    *app.resolve::<Gate>().await.0.lock().unwrap() = Some(open);
    let store = app.resolve::<Store>().await;
    let processor = ProcessorName::new("Gated").unwrap();
    // Waits for the checkpoint while the first batch holds it, so it takes it before the second.
    let other = async {
        opened.await.unwrap();
        store
            .rewind(&ContextName::default(), &processor, async || Ok::<_, String>(()))
            .await
            .unwrap()
            .unwrap();
    };

    let (replayed, ()) = tokio::join!(lamport::replay("Gated"), other);

    assert_eq!(
        replayed.unwrap(),
        Replayed::Rewound(Processed {
            processor: ProcessorName::new("Gated").unwrap(),
            progress: Progress::Busy,
        }),
        "100 of 150 events applied is not caught up"
    );
}
