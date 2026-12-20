//! A worker that stops in the middle of a processor's batch.
//!
//! It stops after the batch applied its events, right before the checkpoint moves. A panic at
//! the failpoint stands in for the stop; the tick catches it, as a queue worker would. The read
//! model's writes and the checkpoint share the batch's transaction, so nothing the stopped batch
//! applied commits, and the next run applies each event once.
//!
//! The tests run on a database that commits, so the stopped batch's transaction really
//! rolls back on a pooled connection that later batches reuse.

mod slow {
    mod serial {
        use fail::FailScenario;
        use lamport::{
            Append, Batch, ContextName, ContextTables, Criterion, EventName, LamportServiceProvider, Parked, Position,
            Processed, Processor, ProcessorName, Progress, RegistersProcessors, Store, StoredEvent, TagKey, TagValue,
        };
        use laravel::db::{self, AssertSqlSafe};
        use laravel::testing::prelude::*;

        use crate::support::committed::{COMMITTED, committed_database, drop_tables};
        use crate::support::{committing_config, event};

        /// The context of this test process, so test processes running at once never drop each
        /// other's tables.
        fn context() -> String {
            format!("crash_processor_{}", std::process::id())
        }

        /// The read model's table, on the database that commits.
        fn roster() -> String {
            format!("{}_roster", context())
        }

        /// Keeps the enrolled students in the read model's table, on the context's connection.
        struct Roster;

        impl lamport::Processor for Roster {
            const NAME: &'static str = "Roster";

            fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
                Ok(vec![Criterion {
                    names: vec![EventName::new("Enrolled")?],
                    tags: Vec::new(),
                }])
            }

            async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
                let student = event
                    .tags
                    .iter()
                    .find(|tag| tag.key.as_str() == "student")
                    .map(|tag| tag.value.as_str().to_owned())
                    .unwrap_or_default();
                db::connection(COMMITTED)?
                    .query(AssertSqlSafe(format!(
                        r#"INSERT INTO "{}" (student) VALUES ($1)"#,
                        roster()
                    )))
                    .bind(student)
                    .statement()
                    .await?;
                Ok(())
            }

            async fn reset(&self) -> laravel::Result<()> {
                Ok(())
            }
        }

        fn crashing() -> Application {
            committing_config()
                .with_env("LAMPORT_CONTEXT", context())
                .with_env("LAMPORT_CONNECTION", COMMITTED)
                .with_providers(|providers| {
                    providers.add(LamportServiceProvider);
                })
                .with_services(|app| {
                    app.lamport_processors().add(Roster);
                })
                .create()
        }

        /// Creates this process's tables and read model, afresh, on the database that commits.
        async fn tables(app: &Application) -> ContextTables {
            committed_database(app).await;
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                ..ContextTables::new(&ContextName::new(context()).unwrap()).unwrap()
            };
            drop_tables(&tables).await;
            let connection = db::connection(COMMITTED).unwrap();
            connection
                .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                .await
                .unwrap();
            for sql in [
                format!(r#"DROP TABLE IF EXISTS "{}""#, roster()),
                format!(
                    r#"CREATE TABLE "{}" (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, student text NOT NULL)"#,
                    roster()
                ),
            ] {
                connection.query(AssertSqlSafe(sql)).statement().await.unwrap();
            }
            tables
        }

        async fn clean_up(tables: &ContextTables) {
            drop_tables(tables).await;
            db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(r#"DROP TABLE IF EXISTS "{}""#, roster())))
                .statement()
                .await
                .unwrap();
        }

        /// Appends an `Enrolled` event for each of `students`.
        async fn enroll(app: &Application, students: &[String]) {
            let store = app.resolve::<Store>().await;
            store
                .append(
                    &ContextName::new(context()).unwrap(),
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

        /// The students in the read model, in the order they were added.
        async fn students() -> Vec<String> {
            db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    r#"SELECT student FROM "{}" ORDER BY id"#,
                    roster()
                )))
                .select_as::<String>()
                .await
                .unwrap()
        }

        /// The processor's checkpoint.
        async fn checkpoint(tables: &ContextTables) -> Option<i64> {
            db::connection(COMMITTED)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    r#"SELECT position FROM "{}" WHERE processor = 'Roster'"#,
                    tables.checkpoints
                )))
                .scalar::<i64>()
                .await
                .unwrap()
        }

        fn advanced(from: u64, to: u64, applied: usize) -> Vec<Processed> {
            vec![Processed {
                processor: ProcessorName::new("Roster").unwrap(),
                progress: Progress::Advanced {
                    from: Position::new(from),
                    to: Position::new(to),
                    applied,
                    parked: 0,
                },
            }]
        }

        fn named(count: usize) -> Vec<String> {
            (0..count).map(|index| format!("s{index}")).collect()
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_before_the_checkpoint_moves_leaves_nothing_applied(app: Application) {
            let scenario = FailScenario::setup();
            let tables = tables(&app).await;
            enroll(&app, &named(2)).await;
            fail::cfg(lamport::failpoints::BEFORE_CHECKPOINT, "1*panic").unwrap();

            let stopped = app.tick("lamport:process").await;

            assert!(stopped.is_err(), "the worker stopped before the checkpoint moved");
            assert_eq!(
                students().await,
                Vec::<String>::new(),
                "nothing the stopped batch applied commits"
            );
            assert_eq!(checkpoint(&tables).await, Some(0));

            let next = lamport::process().await.unwrap();

            assert_eq!(next, advanced(0, 2, 2), "the stopped batch left its checkpoint free");
            assert_eq!(students().await, named(2), "each event applied once");
            assert_eq!(checkpoint(&tables).await, Some(2));
            clean_up(&tables).await;
            scenario.teardown();
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_in_its_second_batch_keeps_the_first_and_the_next_run_applies_the_rest(
            app: Application,
        ) {
            let scenario = FailScenario::setup();
            let tables = tables(&app).await;
            enroll(&app, &named(150)).await;
            fail::cfg(lamport::failpoints::BEFORE_CHECKPOINT, "1*off->1*panic").unwrap();

            let stopped = app.tick("lamport:process").await;

            assert!(stopped.is_err(), "the worker stopped in its second batch");
            assert_eq!(
                students().await,
                named(100),
                "the first batch committed, the second did not"
            );
            assert_eq!(checkpoint(&tables).await, Some(100));

            let next = lamport::process().await.unwrap();

            assert_eq!(next, advanced(100, 150, 50));
            assert_eq!(students().await, named(150), "each event applied once");
            clean_up(&tables).await;
            scenario.teardown();
        }

        /// Applies one batch that parks by `student` and fails at `s0`.
        async fn parking_batch(store: Store) -> Batch<String> {
            store
                .process(
                    &ContextName::new(context()).unwrap(),
                    &ProcessorName::new("Roster").unwrap(),
                    &[],
                    10,
                    Some(&TagKey::new("student").unwrap()),
                    async |events| {
                        for event in events {
                            Roster.apply(event).await.map_err(|error| error.to_string())?;
                            if event.tags[0].value.as_str() == "s0" {
                                return Err("s0 does not fit".to_owned());
                            }
                        }
                        Ok(())
                    },
                )
                .await
                .unwrap()
        }

        #[laravel::test(app = crashing)]
        async fn a_worker_stopped_after_parking_an_event_leaves_nothing_parked(app: Application) {
            let scenario = FailScenario::setup();
            let tables = tables(&app).await;
            enroll(&app, &named(2)).await;
            let store = app.resolve::<Store>().await;
            let parked = async || {
                db::connection(COMMITTED)
                    .unwrap()
                    .query(AssertSqlSafe(format!(r#"SELECT position FROM "{}""#, tables.parked)))
                    .select_as::<i64>()
                    .await
                    .unwrap()
            };
            fail::cfg(lamport::failpoints::BEFORE_CHECKPOINT, "1*panic").unwrap();

            let stopped = laravel::task::spawn(parking_batch(Store::clone(&store))).await;

            assert!(stopped.is_err(), "the worker stopped before the checkpoint moved");
            assert_eq!(parked().await, [] as [i64; 0]);
            assert_eq!(students().await, Vec::<String>::new());
            assert_eq!(checkpoint(&tables).await, Some(0));

            let next = parking_batch(Store::clone(&store)).await;

            assert_eq!(
                next,
                Batch::Applied {
                    from: Position::ZERO,
                    to: Position::new(2),
                    applied: 1,
                    parked: vec![Parked {
                        position: Position::ZERO,
                        values: vec![TagValue::new("s0").unwrap()],
                        error: Some("s0 does not fit".to_owned()),
                    }],
                    head: Position::new(2)
                }
            );
            assert_eq!(parked().await, [0]);
            assert_eq!(students().await, ["s1"], "the failed event's row is undone");
            assert_eq!(checkpoint(&tables).await, Some(2));
            clean_up(&tables).await;
            scenario.teardown();
        }
    }
}
