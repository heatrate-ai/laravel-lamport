//! The tick `lamport:wake`: an append wakes its processors, and a submission its inbox, at once.

mod slow {
    use std::time::{Duration, Instant};

    use lamport::{
        Append, ContextName, ContextTables, Criterion, Decider, EventName, Events, LamportServiceProvider, Position,
        Processor, RegistersCommands, RegistersProcessors, Store, StoredEvent,
    };
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;

    use crate::support::committed::{COMMITTED, committed_database, drop_tables};
    use crate::support::{committing_config, database_url, event};

    /// The tick under test.
    const WAKE: &str = "lamport:wake";

    /// Well under the three seconds the polling ticks wait.
    const PROMPTLY: Duration = Duration::from_secs(2);

    /// This process's own name: tests share the database that commits, and its notifications.
    fn own(name: &str) -> String {
        format!("{name}_{}", std::process::id())
    }

    /// The read model of [`Seen`], on the database that commits.
    fn seen_table() -> String {
        own("wake_seen")
    }

    /// Records each `Noted` event's note, in a table of this process.
    struct Seen;

    impl Processor for Seen {
        const NAME: &'static str = "Seen";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            Ok(vec![Criterion {
                names: vec![EventName::new("Noted")?],
                tags: Vec::new(),
            }])
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            let note = event
                .tags
                .iter()
                .find(|tag| tag.key.as_str() == "note")
                .map(|tag| tag.value.as_str().to_owned());
            db::connection(COMMITTED)?
                .query(AssertSqlSafe(format!(
                    "INSERT INTO {} (note) VALUES ($1)",
                    seen_table()
                )))
                .bind(note.unwrap_or_default())
                .statement()
                .await?;
            Ok(())
        }

        async fn reset(&self) -> laravel::Result<()> {
            db::connection(COMMITTED)?
                .query(AssertSqlSafe(format!("DELETE FROM {}", seen_table())))
                .statement()
                .await?;
            Ok(())
        }
    }

    /// Notes `note`, durably.
    #[derive(lamport::Command)]
    struct Note {
        note: String,
    }

    #[derive(lamport::Event)]
    struct Noted {
        #[tag]
        note: String,
    }

    impl Decider for Note {
        const NAME: &'static str = "Note";
        type State = ();
        type Rejection = String;

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            Ok(Vec::new())
        }

        fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
            Ok(())
        }

        fn decide(&self, (): &()) -> Result<Events, String> {
            Ok(Events::one(&Noted {
                note: self.note.clone(),
            }))
        }
    }

    /// A worker's app whose default context is this process's own, on the database that commits.
    /// It listens through a URL that names this process, so a test can end its connection alone.
    fn waking() -> Application {
        committing_config()
            .with_env("LAMPORT_CONTEXT", own("wake"))
            .with_env("LAMPORT_CONNECTION", COMMITTED)
            .with_env(
                "LAMPORT_LISTEN_URL",
                format!("{}?application_name={}", database_url("lamport_commit"), own("wake")),
            )
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_services(|app| {
                app.lamport_processors().add(Seen);
                app.lamport_commands().add_command::<Note>();
            })
            .create()
    }

    /// The context, its tables, and a store over it, created afresh with the read model.
    async fn prepared(app: &Application) -> (ContextName, ContextTables, Store) {
        committed_database(app).await;
        let context = ContextName::new(own("wake")).unwrap();
        let tables = ContextTables {
            connection: Some(COMMITTED.to_owned()),
            ..ContextTables::new(&context).unwrap()
        };
        drop_tables(&tables).await;
        let connection = db::connection(COMMITTED).unwrap();
        connection
            .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap();
        connection
            .query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {}", seen_table())))
            .statement()
            .await
            .unwrap();
        connection
            .query(AssertSqlSafe(format!(
                "CREATE TABLE {} (note text NOT NULL)",
                seen_table()
            )))
            .statement()
            .await
            .unwrap();
        let store = (*app.resolve::<Store>().await).clone();
        (context, tables, store)
    }

    async fn cleaned(tables: &ContextTables) {
        drop_tables(tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {}", seen_table())))
            .statement()
            .await
            .unwrap();
    }

    /// The notes the processor has seen, in order.
    async fn seen() -> Vec<String> {
        db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT note FROM {} ORDER BY note",
                seen_table()
            )))
            .select_as::<(String,)>()
            .await
            .unwrap()
            .into_iter()
            .map(|(note,)| note)
            .collect()
    }

    fn noted(note: &str) -> Append {
        Append {
            events: vec![event("Noted", &[("note", note)])],
            ..Append::default()
        }
    }

    /// Runs the tick while `act` commits, again and again until `done` holds, as a worker runs
    /// it: a run ends on any notification, another test's among them. Returns how long it took.
    async fn ticks_until<F: Future<Output = bool>>(
        app: &Application,
        act: impl Future<Output = ()>,
        done: impl Fn() -> F,
    ) -> Duration {
        let started = Instant::now();
        let ticking = async {
            loop {
                app.tick(WAKE).await.unwrap();
                if done().await || started.elapsed() > PROMPTLY {
                    break;
                }
            }
        };
        laravel::task::join!(ticking, act);
        started.elapsed()
    }

    /// Whether the processor has seen exactly `notes`.
    async fn has_seen(notes: &[&str]) -> bool {
        seen().await == notes
    }

    #[laravel::test(app = waking)]
    async fn an_append_wakes_the_processors_that_read_its_context_at_once(app: Application) {
        let (context, tables, store) = prepared(&app).await;
        store.append(&context, &noted("before")).await.unwrap();

        // The first run connects, listens, and catches up on what came before.
        app.tick(WAKE).await.unwrap();
        assert_eq!(seen().await, ["before"]);

        let took = ticks_until(
            &app,
            async {
                store.append(&context, &noted("after")).await.unwrap();
            },
            || has_seen(&["after", "before"]),
        )
        .await;

        assert_eq!(seen().await, ["after", "before"]);
        assert!(took < PROMPTLY, "the tick took {took:?}");
        cleaned(&tables).await;
    }

    #[laravel::test(app = waking)]
    async fn a_submission_wakes_its_inbox_at_once(app: Application) {
        let (context, tables, store) = prepared(&app).await;
        app.tick(WAKE).await.unwrap();

        let ran = async || {
            let events = store.read(&context, &[], Position::ZERO, None).await.unwrap().events;
            events
                .iter()
                .map(|event| event.name.as_str().to_owned())
                .collect::<Vec<_>>()
                == ["Noted"]
        };
        let took = ticks_until(
            &app,
            async {
                let note = Note {
                    note: "durable".to_owned(),
                };
                lamport::submit(note, "req-1").await.unwrap();
            },
            ran,
        )
        .await;

        assert!(ran().await, "the command ran");
        assert!(took < PROMPTLY, "the tick took {took:?}");
        cleaned(&tables).await;
    }

    #[laravel::test(app = waking)]
    async fn a_notification_of_another_context_runs_nothing_of_this_one(app: Application) {
        let (context, tables, store) = prepared(&app).await;
        app.tick(WAKE).await.unwrap();
        let other = ContextName::new(own("wake_other")).unwrap();
        let other_tables = ContextTables {
            connection: Some(COMMITTED.to_owned()),
            ..ContextTables::new(&other).unwrap()
        };
        drop_tables(&other_tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_context_tables(tx, &other_tables).await)
            .await
            .unwrap();
        let elsewhere = Store::postgres([(other.clone(), other_tables.clone())]).unwrap();

        // An event of this context that wakes no one, then one of another context that does.
        // One run, which ends on that notification or on another test's: either way, nothing of
        // this context runs.
        let (ticked, ()) = laravel::task::join!(app.tick(WAKE), async {
            store
                .clone()
                .with_notifications(false)
                .append(&context, &noted("unannounced"))
                .await
                .unwrap();
            elsewhere.append(&other, &noted("elsewhere")).await.unwrap();
        });
        ticked.unwrap();

        assert_eq!(seen().await, Vec::<String>::new());
        drop_tables(&other_tables).await;
        cleaned(&tables).await;
    }

    #[laravel::test(app = waking)]
    async fn a_lost_connection_is_opened_again_five_seconds_later_and_catches_up(app: Application) {
        let (context, tables, store) = prepared(&app).await;
        app.tick(WAKE).await.unwrap();

        let ended = db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = '{}'",
                own("wake")
            )))
            .scalar::<i64>()
            .await
            .unwrap();
        assert_eq!(ended, Some(1), "the listening connection is this process's one");
        // Notifications of other tests that arrived before the end are still read first.
        let reported = Instant::now();
        while app.tick(WAKE).await.is_ok() {
            assert!(
                reported.elapsed() < PROMPTLY,
                "the tick never reported the lost connection"
            );
        }
        // The five seconds count from the failure, which the tick just reported; the append
        // below can take a while under load, so the wait is measured from here.
        let lost = Instant::now();
        // Appended while no one listens: its notification is lost.
        store.append(&context, &noted("while away")).await.unwrap();

        app.tick(WAKE).await.unwrap();

        assert!(
            lost.elapsed() >= Duration::from_millis(4_900),
            "opened again after {:?}",
            lost.elapsed()
        );
        assert_eq!(seen().await, ["while away"]);
        let took = ticks_until(
            &app,
            async {
                store.append(&context, &noted("back")).await.unwrap();
            },
            || has_seen(&["back", "while away"]),
        )
        .await;
        assert_eq!(seen().await, ["back", "while away"]);
        assert!(took < PROMPTLY, "the tick took {took:?}");
        cleaned(&tables).await;
    }
}
