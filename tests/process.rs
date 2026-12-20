//! `lamport::process`: each processor applies the events after its checkpoint, in batches, each
//! in one transaction with its checkpoint.

pub mod slow {
    use lamport::config::Lamport;
    use lamport::{
        Append, ContextName, Criterion, EventName, LamportServiceProvider, Position, Processed, Processor,
        ProcessorName, Progress, RegistersProcessors, Store, StoredEvent,
    };
    use laravel::db::{self, AssertSqlSafe};
    use laravel::foundation::ApplicationBuilder;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use crate::support::{configure, event, logging};

    /// The student an event is tagged with.
    pub fn student(event: &StoredEvent) -> String {
        event
            .tags
            .iter()
            .find(|tag| tag.key.as_str() == "student")
            .map(|tag| tag.value.as_str().to_owned())
            .unwrap_or_default()
    }

    /// Criteria selecting the events named `name`.
    pub fn named(name: &str) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(name)?],
            tags: Vec::new(),
        }])
    }

    /// Adds `student` to the read model `table`.
    pub async fn insert(table: &str, student: String) -> laravel::Result<()> {
        db::default_connection()?
            .query(AssertSqlSafe(format!("INSERT INTO {table} (student) VALUES ($1)")))
            .bind(student)
            .statement()
            .await?;
        Ok(())
    }

    /// Keeps the roster of enrolled students, in `roster`.
    pub struct Roster;

    impl Processor for Roster {
        const NAME: &'static str = "Roster";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Enrolled")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            insert("roster", student(event)).await
        }

        async fn reset(&self) -> laravel::Result<()> {
            db::query!("DELETE FROM roster").statement().await?;
            Ok(())
        }
    }

    /// Keeps a roster in `broken`, but fails on `bob`.
    pub struct Broken;

    impl Processor for Broken {
        const NAME: &'static str = "Broken";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Enrolled")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            let student = student(event);
            if student == "bob" {
                return Err(laravel::Error::msg("bob does not fit"));
            }
            insert("broken", student).await
        }

        async fn reset(&self) -> laravel::Result<()> {
            Ok(())
        }
    }

    /// Keeps a roster in `broken`, but panics on `bob`, and when it resets, after writing.
    pub struct Panicking;

    impl Processor for Panicking {
        const NAME: &'static str = "Panicking";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Enrolled")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            let student = student(event);
            insert("broken", student.clone()).await?;
            assert!(student != "bob", "bob does not fit");
            Ok(())
        }

        async fn reset(&self) -> laravel::Result<()> {
            db::query!("DELETE FROM broken").statement().await?;
            panic!("the roster is in use")
        }
    }

    /// Keeps a roster in `broken`, parking by student, but fails on `bob` after writing.
    pub struct Seats;

    impl Processor for Seats {
        const NAME: &'static str = "Seats";
        const PARK_BY: Option<&'static str> = Some("student");

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Enrolled")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            let student = student(event);
            insert("broken", student.clone()).await?;
            if student == "bob" {
                return Err(laravel::Error::msg("bob does not fit"));
            }
            Ok(())
        }

        async fn reset(&self) -> laravel::Result<()> {
            db::query!("DELETE FROM broken").statement().await?;
            Ok(())
        }
    }

    /// Keeps the students charged in the `billing` context, in `ledger`.
    struct Ledger;

    impl Processor for Ledger {
        const NAME: &'static str = "Ledger";
        const CONTEXT: Option<&'static str> = Some("billing");

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Charged")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            insert("ledger", student(event)).await
        }

        async fn reset(&self) -> laravel::Result<()> {
            Ok(())
        }
    }

    /// The test app on `PostgreSQL`, with the `billing` context and the processors `register`
    /// adds.
    pub fn with(register: fn(&mut lamport::Processors)) -> ApplicationBuilder {
        configure()
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_config(|config, env| {
                config.section_mut::<Lamport>().add_context(env, "billing");
            })
            .with_services(move |app| register(app.lamport_processors()))
    }

    pub fn roster() -> Application {
        with(|processors| {
            processors.add(Roster);
        })
        .create()
    }

    pub fn roster_and_broken() -> Application {
        with(|processors| {
            processors.add(Broken).add(Roster);
        })
        .create()
    }

    pub fn panicking_and_roster() -> Application {
        with(|processors| {
            processors.add(Panicking).add(Roster);
        })
        .create()
    }

    pub fn seats() -> Application {
        with(|processors| {
            processors.add(Seats);
        })
        .create()
    }

    fn ledger() -> Application {
        with(|processors| {
            processors.add(Ledger);
        })
        .create()
    }

    /// Creates the read models' tables in the test's database.
    pub async fn read_models() {
        for table in ["roster", "broken", "ledger"] {
            db::default_connection()
                .unwrap()
                .query(AssertSqlSafe(format!(
                    "CREATE TABLE {table} (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, student text NOT NULL)"
                )))
                .statement()
                .await
                .unwrap();
        }
    }

    /// The students in the read model `table`, in the order they were added.
    pub async fn students(table: &str) -> Vec<String> {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!("SELECT student FROM {table} ORDER BY id")))
            .select_as::<String>()
            .await
            .unwrap()
    }

    /// The checkpoints in `table`, by processor.
    pub async fn checkpoints(table: &str) -> Vec<(String, i64)> {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT processor, position FROM {table} ORDER BY processor"
            )))
            .select_as::<(String, i64)>()
            .await
            .unwrap()
    }

    /// Appends `events`, each `(name, student)`, to `context`.
    pub async fn append(app: &Application, context: &str, events: &[(&str, &str)]) {
        let store = app.resolve::<Store>().await;
        store
            .append(
                &ContextName::new(context).unwrap(),
                &Append {
                    events: events
                        .iter()
                        .map(|(name, student)| event(name, &[("student", student)]))
                        .collect(),
                    ..Append::default()
                },
            )
            .await
            .unwrap();
    }

    pub fn advanced(processor: &str, from: u64, to: u64, applied: usize) -> Processed {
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

    #[laravel::test(app = roster)]
    async fn a_processor_applies_the_selected_events_in_order_and_advances_its_checkpoint(app: Application) {
        read_models().await;
        append(
            &app,
            "lamport",
            &[("Enrolled", "ada"), ("Charged", "ada"), ("Enrolled", "bob")],
        )
        .await;

        let processed = lamport::process().await.unwrap();

        assert_eq!(processed, [advanced("Roster", 0, 3, 2)]);
        assert_eq!(students("roster").await, ["ada", "bob"]);
        assert_eq!(checkpoints("lamport_checkpoints").await, [("Roster".to_owned(), 3)]);
    }

    #[laravel::test(app = roster)]
    async fn a_processor_applies_only_the_events_after_its_checkpoint(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada")]).await;
        lamport::process().await.unwrap();
        append(&app, "lamport", &[("Charged", "ada"), ("Enrolled", "cy")]).await;

        let again = lamport::process().await.unwrap();
        let idle = lamport::process().await.unwrap();

        assert_eq!(again, [advanced("Roster", 1, 3, 1)]);
        assert_eq!(idle, [advanced("Roster", 3, 3, 0)], "nothing new is applied");
        assert_eq!(students("roster").await, ["ada", "cy"]);
    }

    #[laravel::test(app = roster)]
    async fn a_processor_catches_up_over_many_batches(app: Application) {
        read_models().await;
        let names: Vec<String> = (0..250).map(|index| format!("s{index}")).collect();
        let events: Vec<(&str, &str)> = names.iter().map(|name| ("Enrolled", name.as_str())).collect();
        append(&app, "lamport", &events).await;

        let processed = lamport::process().await.unwrap();

        assert_eq!(processed, [advanced("Roster", 0, 250, 250)]);
        assert_eq!(students("roster").await, names);
    }

    #[laravel::test(app = roster_and_broken)]
    async fn a_failing_processor_keeps_its_checkpoint_and_nothing_it_applied_and_the_others_go_on(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;

        let processed = lamport::process().await.unwrap();

        assert_eq!(processed.len(), 2);
        assert_eq!(processed[0].processor.as_str(), "Broken");
        assert!(
            matches!(&processed[0].progress, Progress::Failed { error } if error.contains("bob does not fit")),
            "{processed:?}"
        );
        assert_eq!(processed[1], advanced("Roster", 0, 2, 2));
        assert_eq!(
            students("broken").await,
            Vec::<String>::new(),
            "ada's row rolled back with bob's failure"
        );
        assert_eq!(
            checkpoints("lamport_checkpoints").await,
            [("Broken".to_owned(), 0), ("Roster".to_owned(), 2)]
        );
    }

    #[laravel::test(app = panicking_and_roster)]
    async fn a_processor_that_panics_fails_like_any_other_and_the_others_go_on(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;

        let ticked = app.tick("lamport:process").await;

        assert_eq!(students("roster").await, ["ada", "bob"], "registered after it");
        assert_eq!(
            students("broken").await,
            Vec::<String>::new(),
            "what it wrote rolled back"
        );
        assert_eq!(
            checkpoints("lamport_checkpoints").await,
            [("Panicking".to_owned(), 0), ("Roster".to_owned(), 2)]
        );
        assert_eq!(ticked.unwrap_err().to_string(), "the processor `Panicking` failed");
        assert_eq!(
            lamport::process().await.unwrap()[0].progress,
            Progress::Failed {
                error: "it panicked: bob does not fit".to_owned()
            }
        );
    }

    /// `Seats`'s run from `from` to `to`.
    pub fn parked(from: u64, to: u64, applied: usize, parked: usize) -> Processed {
        Processed {
            processor: ProcessorName::new("Seats").unwrap(),
            progress: Progress::Advanced {
                from: Position::new(from),
                to: Position::new(to),
                applied,
                parked,
            },
        }
    }

    #[laravel::test(app = seats)]
    async fn a_processor_that_parks_goes_on_past_a_failing_event_and_logs_it_once(app: Application) {
        read_models().await;
        let logged = logging();
        append(
            &app,
            "lamport",
            &[
                ("Enrolled", "ada"),
                ("Enrolled", "bob"),
                ("Enrolled", "bob"),
                ("Enrolled", "cy"),
            ],
        )
        .await;

        let processed = lamport::process().await.unwrap();
        let again = lamport::process().await.unwrap();

        assert_eq!(processed, [parked(0, 4, 2, 2)]);
        assert_eq!(again, [parked(4, 4, 0, 0)]);
        assert_eq!(students("broken").await, ["ada", "cy"], "bob's row is undone");
        assert_eq!(
            logged.lines(),
            [
                r"an event processor failed to apply an event and parked it processor=Seats position=1 error=bob does not fit"
            ],
            "once, though the batch was applied twice, and in no span"
        );
    }

    #[laravel::test(app = seats)]
    async fn an_event_that_fails_again_is_logged_each_time_with_its_attempts(app: Application) {
        read_models().await;
        let logged = logging();
        let start: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        app.travel_to(start);
        append(&app, "lamport", &[("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();

        app.travel_to(start + std::time::Duration::from_secs(10));
        let again = lamport::process().await.unwrap();

        assert_eq!(again, [parked(1, 1, 0, 0)]);
        assert_eq!(
            logged.lines().last().unwrap(),
            "an event processor failed again to apply a parked event processor=Seats position=0 attempts=2 \
             error=bob does not fit"
        );
    }

    #[laravel::test(app = seats)]
    async fn a_run_goes_on_after_a_full_batch_of_parked_events(app: Application) {
        read_models().await;
        let mut events = vec![("Enrolled", "bob"); 100];
        events.push(("Enrolled", "cy"));
        append(&app, "lamport", &events).await;

        let processed = lamport::process().await.unwrap();

        assert_eq!(processed, [parked(0, 101, 1, 100)]);
    }

    #[laravel::test(app = seats)]
    async fn a_run_goes_on_to_new_events_after_a_batch_of_retries_that_fail_again(app: Application) {
        read_models().await;
        let start: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
        app.travel_to(start);
        append(&app, "lamport", &[("Enrolled", "bob"); 101]).await;
        lamport::process().await.unwrap();

        app.travel_to(start + std::time::Duration::from_secs(10));
        append(&app, "lamport", &[("Enrolled", "cy")]).await;
        let processed = lamport::process().await.unwrap();

        assert_eq!(processed, [parked(101, 102, 1, 0)]);
    }

    #[laravel::test(app = seats)]
    async fn an_event_without_the_tag_fails_the_processor_while_anything_is_parked(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;
        app.resolve::<Store>()
            .await
            .append(
                &ContextName::default(),
                &Append {
                    events: vec![event("Enrolled", &[])],
                    ..Append::default()
                },
            )
            .await
            .unwrap();

        let processed = lamport::process().await.unwrap();

        assert_eq!(
            processed[0].progress,
            Progress::Failed {
                error: "the event at position 2 has no `student` tag, so it waits until nothing is parked".to_owned()
            }
        );
        assert_eq!(students("broken").await, ["ada"], "what came before it is kept");
        assert_eq!(checkpoints("lamport_checkpoints").await, [("Seats".to_owned(), 2)]);
    }

    #[laravel::test(app = ledger)]
    async fn a_processor_reads_its_own_context(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Charged", "ada")]).await;
        append(&app, "billing", &[("Charged", "bob")]).await;

        let processed = lamport::process().await.unwrap();

        assert_eq!(processed, [advanced("Ledger", 0, 1, 1)]);
        assert_eq!(students("ledger").await, ["bob"]);
        assert_eq!(checkpoints("billing_checkpoints").await, [("Ledger".to_owned(), 1)]);
        assert_eq!(checkpoints("lamport_checkpoints").await, []);
    }

    #[laravel::test(app = roster)]
    async fn queue_workers_run_the_processors_in_a_tick(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada")]).await;

        app.tick("lamport:process").await.unwrap();

        assert_eq!(students("roster").await, ["ada"]);
    }

    mod committed {
        use lamport::{Batch, ContextName, ContextTables, LamportServiceProvider, Position, ProcessorName, Store};
        use laravel::testing::prelude::*;

        use crate::support::committed::{COMMITTED, committed_database, drop_tables};
        use crate::support::committing_config;

        /// The context of this test process, so test processes running at once never drop each
        /// other's tables.
        fn context() -> String {
            format!("process_{}", std::process::id())
        }

        fn racing() -> Application {
            committing_config()
                .with_env("LAMPORT_CONTEXT", context())
                .with_env("LAMPORT_CONNECTION", COMMITTED)
                .with_providers(|providers| {
                    providers.add(LamportServiceProvider);
                })
                .create()
        }

        #[laravel::test(app = racing)]
        async fn one_worker_at_a_time_applies_a_processors_events(app: Application) {
            committed_database(&app).await;
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                ..ContextTables::new(&ContextName::new(context()).unwrap()).unwrap()
            };
            drop_tables(&tables).await;
            laravel::db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                .await
                .unwrap();
            let store = app.resolve::<Store>().await;
            let (context, processor) = (
                ContextName::new(context()).unwrap(),
                ProcessorName::new("Roster").unwrap(),
            );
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

            assert_eq!(second, Ok(Batch::Busy), "the second worker finds the checkpoint held");
            assert_eq!(
                first,
                Ok(Batch::Applied {
                    from: Position::ZERO,
                    to: Position::ZERO,
                    applied: 0,
                    parked: Vec::new(),
                    retried: Vec::new(),
                    head: Position::ZERO
                })
            );
            drop_tables(&tables).await;
        }
    }
}
