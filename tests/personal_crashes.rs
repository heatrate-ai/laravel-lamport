//! A durable command whose attempt rolls back after it wrote personal data on a connection
//! apart from the events: the data stays without an event until the prune removes it.

mod slow {
    mod serial {
        use fail::FailScenario;
        use lamport::{
            CommandStatus, ContextName, ContextTables, Criterion, Decider, Event, EventName, Events,
            LamportServiceProvider, Personal, PersonalDataErased, Position, RegistersCommands, Store, StoredEvent, Tag,
        };
        use laravel::config::database::ConnectionConfig;
        use laravel::db::{self, AssertSqlSafe};
        use laravel::testing::prelude::*;
        use laravel::time::Timestamp;

        use crate::support::committed::{COMMITTED, committed_database, drop_tables};
        use crate::support::{committing_config, database_url};

        /// The connection the personal data is on: the server's `postgres` database.
        const PERSONAL: &str = "personal";

        /// A student registered, with their email as personal data.
        #[lamport::event]
        struct Registered {
            #[tag]
            student: String,
            #[personal(subject = "student")]
            email: Personal<String>,
        }

        /// The events a registration depends on: the student's.
        fn of(student: &str) -> lamport::Result<Vec<Criterion>> {
            Ok(vec![Criterion {
                names: vec![EventName::new("Registered")?],
                tags: vec![Tag::new("student", student)?],
            }])
        }

        /// Registers a student once, durably, with an email the inbox keeps as any other field.
        #[derive(lamport::Command)]
        struct Register {
            student: String,
            email: String,
        }

        impl Decider for Register {
            const NAME: &'static str = "Register";
            type State = ();
            type Rejection = String;

            fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
                of(&self.student)
            }

            fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
                Ok(())
            }

            fn decide(&self, (): &()) -> Result<Events, String> {
                Ok(Events::one(&Registered {
                    student: self.student.clone(),
                    email: self.email.clone().into(),
                }))
            }
        }

        /// Registers a student once, durably, with an email the inbox keeps as personal data.
        #[derive(lamport::Command)]
        struct RegisterPrivately {
            student: String,
            #[personal(subject = "student")]
            email: Personal<String>,
        }

        impl Decider for RegisterPrivately {
            const NAME: &'static str = "RegisterPrivately";
            type State = ();
            type Rejection = String;

            fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
                of(&self.student)
            }

            fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
                Ok(())
            }

            fn decide(&self, (): &()) -> Result<Events, String> {
                Ok(Events::one(&Registered {
                    student: self.student.clone(),
                    email: self.email.clone(),
                }))
            }
        }

        /// The context of this test process, so test processes running at once never drop each
        /// other's tables.
        fn context() -> String {
            format!("personal_crash_{}", std::process::id())
        }

        /// The test app: one context, its events on the database that commits and its personal
        /// data on the `postgres` database, with a lease of 30 seconds.
        fn crashing() -> Application {
            committing_config()
                .with_env("LAMPORT_CONTEXT", context())
                .with_env("LAMPORT_CONNECTION", COMMITTED)
                .with_env("LAMPORT_PERSONAL_CONNECTION", PERSONAL)
                .with_env("LAMPORT_COMMAND_LEASE", "30")
                .with_config(|config, _env| {
                    config
                        .database
                        .add_connection(PERSONAL, ConnectionConfig::new(database_url("postgres")));
                })
                .with_providers(|providers| {
                    providers.add(LamportServiceProvider);
                })
                .with_services(|app| {
                    app.lamport_commands()
                        .add_command::<Register>()
                        .add_command::<RegisterPrivately>();
                })
                .create()
        }

        fn at(time: &str) -> Timestamp {
            time.parse().unwrap()
        }

        /// Creates this process's tables, afresh: the events' on the database that commits, the
        /// personal data's on its own connection.
        async fn tables(app: &Application) -> ContextTables {
            committed_database(app).await;
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                personal_connection: Some(PERSONAL.to_owned()),
                ..ContextTables::new(&ContextName::new(context()).unwrap()).unwrap()
            };
            drop_tables(&tables).await;
            drop_personal_tables(&tables).await;
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                .await
                .unwrap();
            db::connection(PERSONAL)
                .unwrap()
                .transaction(async |tx| lamport::create_personal_tables(tx, &tables).await)
                .await
                .unwrap();
            tables
        }

        async fn drop_personal_tables(tables: &ContextTables) {
            db::connection(PERSONAL)
                .unwrap()
                .transaction(async |tx| lamport::drop_personal_tables(tx, tables).await)
                .await
                .unwrap();
        }

        /// The rows of personal data: subject and fields.
        async fn personal_rows(tables: &ContextTables) -> Vec<(String, Option<String>)> {
            db::connection(PERSONAL)
                .unwrap()
                .query(AssertSqlSafe(format!(
                    r#"SELECT subject_value, fields::text FROM "{}" ORDER BY written_at"#,
                    tables.personal
                )))
                .select_as::<(String, Option<String>)>()
                .await
                .unwrap()
        }

        /// The emails the context's events hold, read through the store.
        async fn emails(store: &Store) -> Vec<String> {
            store
                .read(&ContextName::new(context()).unwrap(), &[], Position::ZERO, None)
                .await
                .unwrap()
                .events
                .iter()
                .filter_map(|event| event.decode::<Registered>().unwrap())
                .filter_map(|registered| registered.email.into_known())
                .collect()
        }

        #[laravel::test(app = crashing)]
        async fn a_command_whose_subject_is_erased_while_it_runs_settles_as_dead(app: Application) {
            let tables = tables(&app).await;
            let store = app.resolve::<Store>().await;
            let register = RegisterPrivately {
                student: "ada".to_owned(),
                email: "ada@example.com".to_owned().into(),
            };
            lamport::submit(register, "req-1").await.unwrap();
            let (begin, told) = tokio::sync::oneshot::channel();
            let working = laravel::task::spawn(async move {
                told.await.unwrap();
                lamport::work().context(context()).await
            });

            // The worker claims the command and waits to read the events, while Ada is erased.
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| {
                    tx.query(AssertSqlSafe(format!(r#"LOCK TABLE "{}""#, tables.events)))
                        .statement()
                        .await?;
                    begin.send(()).unwrap();
                    crate::support::committed::until_waiting_for_a_lock(&context(), || working.is_finished()).await;
                    lamport::erase(Tag::new("student", "ada")?).await?;
                    Ok(())
                })
                .await
                .unwrap();
            let worked = working.await.unwrap().unwrap().unwrap();

            let context = ContextName::new(context()).unwrap();
            let events = store.read(&context, &[], Position::ZERO, None).await.unwrap().events;
            let dead = store.dead_letters(&context).await.unwrap();
            assert_eq!(worked.settled, Some(CommandStatus::Dead));
            assert_eq!(
                events.iter().map(|event| event.name.as_str()).collect::<Vec<_>>(),
                [<PersonalDataErased as Event>::NAME]
            );
            assert_eq!(
                dead.iter().map(|letter| letter.error.as_str()).collect::<Vec<_>>(),
                ["the personal data of its subject `student` was erased while it ran"]
            );
            drop_tables(&tables).await;
            drop_personal_tables(&tables).await;
        }

        #[laravel::test(app = crashing)]
        async fn a_rolled_back_attempt_leaves_personal_data_the_prune_removes(app: Application) {
            let scenario = FailScenario::setup();
            let tables = tables(&app).await;
            let store = app.resolve::<Store>().await;
            app.travel_to(at("2026-12-14T09:00:00Z"));
            let register = Register {
                student: "ada".to_owned(),
                email: "ada@example.com".to_owned(),
            };
            lamport::submit(register, "req-1").await.unwrap();
            fail::cfg(lamport::failpoints::AFTER_APPEND, "1*panic").unwrap();
            assert!(app.tick("lamport:work").await.is_err(), "the first attempt stopped");
            app.travel_to(at("2026-12-14T09:00:30Z"));
            app.tick("lamport:work").await.unwrap();
            let email = Some(r#"{"email":"ada@example.com"}"#.to_owned());
            assert_eq!(
                personal_rows(&tables).await,
                [("ada".to_owned(), email.clone()), ("ada".to_owned(), email.clone())],
                "the stopped attempt's personal data stays"
            );

            app.travel_to(at("2026-12-14T09:59:59Z"));
            let early = store.prune_personal(std::time::Duration::from_hours(1)).await;
            app.travel_to(at("2026-12-14T10:00:31Z"));
            let pruned = store.prune_personal(std::time::Duration::from_hours(1)).await;

            assert_eq!(early, Ok(0), "written within the hour");
            assert_eq!(pruned, Ok(1));
            assert_eq!(personal_rows(&tables).await, [("ada".to_owned(), email)]);
            assert_eq!(emails(&store).await, ["ada@example.com"]);
            drop_tables(&tables).await;
            drop_personal_tables(&tables).await;
            scenario.teardown();
        }
    }
}
