//! `lamport:work` on PostgreSQL: a submission wakes it at once, not at its next poll.

mod slow {
    use std::time::{Duration, Instant};

    use lamport::{
        ContextName, ContextTables, Criterion, Decider, Events, LamportServiceProvider, Position, RegistersCommands,
        Store, StoredEvent,
    };
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;

    use crate::support::committed::{COMMITTED, committed_database, drop_tables};
    use crate::support::{committing_config, database_url};

    /// Well under the seconds the command waits between polls in these tests.
    const PROMPTLY: Duration = Duration::from_secs(2);

    /// This process's own name: tests share the database that commits, and its notifications.
    fn own() -> String {
        format!("work_wakes_{}", std::process::id())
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
    /// It listens through a URL that names this process, so a test can find its connection.
    fn working() -> Application {
        committing_config()
            .with_env("LAMPORT_CONTEXT", own())
            .with_env("LAMPORT_CONNECTION", COMMITTED)
            .with_env(
                "LAMPORT_LISTEN_URL",
                format!("{}?application_name={}", database_url("lamport_commit"), own()),
            )
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_services(|app| {
                app.lamport_commands().add_command::<Note>();
            })
            .create()
    }

    /// The context, its tables, and a store over it, created afresh.
    async fn prepared(app: &Application) -> (ContextName, ContextTables, Store) {
        committed_database(app).await;
        let context = ContextName::new(own()).unwrap();
        let tables = ContextTables {
            connection: Some(COMMITTED.to_owned()),
            ..ContextTables::new(&context).unwrap()
        };
        drop_tables(&tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap();
        let store = (*app.resolve::<Store>().await).clone();
        (context, tables, store)
    }

    /// Waits until this process's listening connection has run `LISTEN`.
    async fn listening() {
        let started = Instant::now();
        loop {
            let found = db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    "SELECT count(*) FROM pg_stat_activity WHERE application_name = '{}' AND query LIKE 'LISTEN%'",
                    own()
                )))
                .scalar::<i64>()
                .await
                .unwrap();
            if found == Some(1) {
                return;
            }
            assert!(started.elapsed() < PROMPTLY, "`lamport:work` never listened");
            laravel::task::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Ends this process's listening connection, as a database restart would.
    async fn cut() {
        let ended = db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = '{}'",
                own()
            )))
            .scalar::<i64>()
            .await
            .unwrap();
        assert_eq!(ended, Some(1), "the listening connection is this process's one");
    }

    /// Submits a note while `lamport:work` runs with `arguments`, once `ready` returns, and
    /// returns how long the command took to append its event. Fails if the command stops.
    async fn worked(
        app: &Application,
        arguments: &str,
        ready: impl Future<Output = ()>,
        context: &ContextName,
        store: &Store,
    ) -> Duration {
        let command = app.command(&format!("lamport:work {arguments}")).into_future();
        let submitted = async {
            ready.await;
            let started = Instant::now();
            let note = Note {
                note: "durable".to_owned(),
            };
            lamport::submit(note, "req-1").await.unwrap();
            loop {
                let events = store.read(context, &[], Position::ZERO, None).await.unwrap().events;
                if !events.is_empty() || started.elapsed() > PROMPTLY * 3 {
                    return started.elapsed();
                }
                laravel::task::sleep(Duration::from_millis(20)).await;
            }
        };
        laravel::task::select! {
            ran = command => {
                ran.assert_successful();
                panic!("`lamport:work` stopped: {}", ran.error_output())
            }
            took = submitted => took,
        }
    }

    #[laravel::test(app = working)]
    async fn a_submission_wakes_lamport_work_before_its_next_poll(app: Application) {
        let (context, tables, store) = prepared(&app).await;

        let took = worked(&app, "--sleep 30", listening(), &context, &store).await;

        assert!(took < PROMPTLY, "the command was worked after {took:?}");
        drop_tables(&tables).await;
    }

    #[laravel::test(app = working)]
    async fn lamport_work_carries_on_polling_once_its_listening_connection_is_lost(app: Application) {
        let (context, tables, store) = prepared(&app).await;

        let took = worked(
            &app,
            "--sleep 1",
            async {
                listening().await;
                cut().await;
            },
            &context,
            &store,
        )
        .await;

        assert!(took < PROMPTLY * 2, "the command was worked after {took:?}");
        drop_tables(&tables).await;
    }
}
