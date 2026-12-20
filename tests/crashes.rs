//! A worker that stops partway through a durable command.
//!
//! It stops after its claim, after its append, or right before marking the command done. A panic at a failpoint stands in for the stop; the tick
//! that runs the worker catches it, as a queue worker would. Nothing the stopped attempt did
//! commits, its lease keeps other workers off until it runs out, and the next worker appends the
//! command's events exactly once. A command that stops every worker ends as a dead letter.
//!
//! The tests run on a database that commits, so a stopped attempt's transaction really
//! rolls back on a pooled connection that later attempts reuse.

mod slow {
    mod serial {
        use fail::FailScenario;
        use lamport::{
            AppendId, CommandId, ContextName, ContextTables, LamportServiceProvider, Position, RegistersCommands, Store,
        };
        use laravel::db::{self, AssertSqlSafe};
        use laravel::testing::prelude::*;
        use laravel::time::Timestamp;

        use crate::submit::{Enroll, enroll};
        use crate::support::committed::{COMMITTED, committed_database, drop_tables};
        use crate::support::committing_config;

        /// The context of this test process, so test processes running at once never drop each
        /// other's tables.
        fn context() -> String {
            format!("crash_{}", std::process::id())
        }

        /// The test app: one context, on the database that commits, with three attempts a
        /// command and a lease of 30 seconds.
        fn crashing() -> Application {
            committing_config()
                .with_env("LAMPORT_CONTEXT", context())
                .with_env("LAMPORT_CONNECTION", COMMITTED)
                .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "3")
                .with_env("LAMPORT_COMMAND_LEASE", "30")
                .with_providers(|providers| {
                    providers.add(LamportServiceProvider);
                })
                .with_services(|app| {
                    app.lamport_commands().add_command::<Enroll>();
                })
                .create()
        }

        fn at(time: &str) -> Timestamp {
            time.parse().unwrap()
        }

        /// Creates this process's tables, afresh, on the database that commits.
        async fn tables(app: &Application) -> ContextTables {
            committed_database(app).await;
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                ..ContextTables::new(&ContextName::new(context()).unwrap()).unwrap()
            };
            drop_tables(&tables).await;
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                .await
                .unwrap();
            tables
        }

        /// The command `id`: status, attempts, and when its lease runs out, as text in UTC.
        async fn row(tables: &ContextTables, id: CommandId) -> (String, i32, Option<String>) {
            db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    r#"SELECT status, attempts, to_char(locked_until AT TIME ZONE 'UTC', 'HH24:MI:SS')
                       FROM "{}" WHERE id = {}"#,
                    tables.commands,
                    id.value()
                )))
                .select_one_as::<(String, i32, Option<String>)>()
                .await
                .unwrap()
                .unwrap()
        }

        /// The events of the context, read through the store: name and student, in order.
        async fn events(app: &Application) -> Vec<(String, String)> {
            let store = app.resolve::<Store>().await;
            store
                .read(&ContextName::new(context()).unwrap(), &[], Position::ZERO, None)
                .await
                .unwrap()
                .events
                .into_iter()
                .map(|event| {
                    let student = event
                        .tags
                        .iter()
                        .find(|tag| tag.key.as_str() == "student")
                        .map_or_else(String::new, |tag| tag.value.as_str().to_owned());
                    (event.name.as_str().to_owned(), student)
                })
                .collect()
        }

        /// The dead letters: command, attempts, and error.
        async fn dead_letters(tables: &ContextTables) -> Vec<(i64, i32, String)> {
            db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    r#"SELECT command_id, attempts, error FROM "{}" ORDER BY id"#,
                    tables.dead_letters
                )))
                .select_as::<(i64, i32, String)>()
                .await
                .unwrap()
        }

        /// Stops a worker once at `failpoint`, and checks that the command is appended exactly
        /// once and done after the lease runs out.
        async fn a_worker_stopped_at(app: &Application, failpoint: &str) {
            let scenario = FailScenario::setup();
            let tables = tables(app).await;
            app.travel_to(at("2026-12-14T09:00:00Z"));
            let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
            fail::cfg(failpoint, "1*panic").unwrap();

            let stopped = app.tick("lamport:work").await;

            assert!(stopped.is_err(), "the worker stopped at {failpoint}");
            assert_eq!(
                row(&tables, id).await,
                ("pending".to_owned(), 1, Some("09:00:30".to_owned())),
                "the stopped attempt keeps its lease"
            );
            assert_eq!(events(app).await, [], "nothing the stopped attempt appended commits");
            assert_eq!(
                lamport::work().await,
                Ok(None),
                "no worker takes it while the lease holds"
            );

            app.travel_to(at("2026-12-14T09:00:30Z"));
            app.tick("lamport:work").await.unwrap();

            assert_eq!(row(&tables, id).await, ("done".to_owned(), 2, None));
            assert_eq!(
                events(app).await,
                [("Enrolled".to_owned(), "ada".to_owned())],
                "appended exactly once"
            );
            let store = app.resolve::<Store>().await;
            let receipt = store
                .receipt(
                    &ContextName::new(context()).unwrap(),
                    None,
                    &AppendId::new("req-1").unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                receipt, None,
                "the run leaves no receipt: its transaction makes it once"
            );
            drop_tables(&tables).await;
            scenario.teardown();
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_after_its_claim_leaves_the_command_to_the_next(app: Application) {
            a_worker_stopped_at(&app, lamport::failpoints::AFTER_CLAIM).await;
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_after_its_append_leaves_no_events_and_the_command_to_the_next(app: Application) {
            a_worker_stopped_at(&app, lamport::failpoints::AFTER_APPEND).await;
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_before_marking_the_command_done_leaves_it_to_the_next(app: Application) {
            a_worker_stopped_at(&app, lamport::failpoints::BEFORE_DONE).await;
        }

        #[laravel::test(app = crashing)]
        async fn a_command_that_stops_every_worker_ends_as_a_dead_letter(app: Application) {
            let scenario = FailScenario::setup();
            let tables = tables(&app).await;
            app.travel_to(at("2026-12-14T09:00:00Z"));
            let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
            fail::cfg(lamport::failpoints::AFTER_APPEND, "panic").unwrap();

            for time in ["09:00:00", "09:00:30", "09:01:00"] {
                app.travel_to(at(&format!("2026-12-14T{time}Z")));
                assert!(app.tick("lamport:work").await.is_err(), "the worker stopped at {time}");
            }
            app.travel_to(at("2026-12-14T09:01:30Z"));
            app.tick("lamport:work").await.unwrap();

            assert_eq!(row(&tables, id).await, ("dead".to_owned(), 4, None));
            assert_eq!(
                dead_letters(&tables).await,
                [(
                    id.value(),
                    4,
                    "internal invariant violated: the command used its 3 attempts: the last ended with its \
                     lease, before it finished"
                        .to_owned()
                )]
            );
            assert_eq!(events(&app).await, [], "no stopped attempt appended anything");
            drop_tables(&tables).await;
            scenario.teardown();
        }
    }
}
