//! Appenders that meet: on a database that commits, each on a connection of its own (D22).

mod slow {
    use lamport::{Append, Condition, ContextName, ContextTables, Error, Position, Store};
    use laravel::config::database::ConnectionConfig;
    use laravel::db::{self, AssertSqlSafe, DatabaseManager};
    use laravel::testing::prelude::*;

    use crate::support::{database_url, event, tagged};

    /// The connection to the database that commits.
    const COMMITTED: &str = "committed";

    /// Creates the `lamport_commit` database if it is missing, and names it [`COMMITTED`].
    async fn committed_database(app: &Application) {
        let exists = db::query!("SELECT count(*) FROM pg_database WHERE datname = 'lamport_commit'")
            .scalar::<i64>()
            .await
            .unwrap();
        if exists == Some(0) {
            // Another test process may create it first.
            if let Err(error) = db::query!("CREATE DATABASE lamport_commit").statement().await {
                assert!(error.to_string().contains("already exists"), "{error}");
            }
        }
        app.resolve::<DatabaseManager>()
            .await
            .add_connection(COMMITTED, ConnectionConfig::new(database_url("lamport_commit")));
    }

    /// Drops `tables` if they exist.
    async fn drop_tables(tables: &ContextTables) {
        let names: Vec<String> = [&tables.events, &tables.tags, &tables.append_receipts, &tables.head]
            .iter()
            .map(|table| format!(r#""{table}""#))
            .collect();
        db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {}", names.join(", "))))
            .statement()
            .await
            .unwrap();
    }

    #[laravel::test(app = crate::support::committing)]
    async fn of_twenty_conditional_appenders_on_one_tag_exactly_one_wins_a_hundred_times(app: Application) {
        committed_database(&app).await;
        // Each process has a context of its own, so runs at once never drop each other's tables.
        let context = ContextName::new(format!("race_{}", std::process::id())).unwrap();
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
        let store = Store::postgres([(context.clone(), tables.clone())]).unwrap();

        for round in 0..100_u64 {
            let marker = store.read(&context, &[], Position::ZERO, Some(0)).await.unwrap().head;
            assert_eq!(marker, Position::new(round));
            let tag = format!("round-{round}");
            let appenders: Vec<_> = (0..20)
                .map(|_| {
                    let (store, context, tag) = (store.clone(), context.clone(), tag.clone());
                    laravel::task::spawn(async move {
                        let tags = [("round", tag.as_str())];
                        let append = Append {
                            events: vec![event("Claimed", &tags)],
                            condition: Some(Condition {
                                marker,
                                criteria: vec![tagged(&tags)],
                            }),
                            id: None,
                        };
                        store.append(&context, &append).await
                    })
                })
                .collect();

            let mut won = Vec::new();
            for appender in appenders {
                match appender.await.unwrap() {
                    Ok(appended) => won.push(appended.first),
                    Err(Error::ConditionFailed) => {}
                    Err(other) => panic!("round {round}: unexpected {other}"),
                }
            }
            assert_eq!(won, [marker], "round {round}");
        }

        let all = store.read(&context, &[], Position::ZERO, None).await.unwrap();
        assert_eq!(all.head, Position::new(100));
        let positions: Vec<u64> = all.events.iter().map(|event| event.position.value()).collect();
        assert_eq!(positions, (0..100).collect::<Vec<_>>());
        drop_tables(&tables).await;
    }

    /// The database that commits, through sessions that default to `REPEATABLE READ`.
    const STRICT: &str = "strict";

    #[laravel::test(app = crate::support::committing)]
    async fn appenders_that_wait_under_a_stricter_isolation_level_are_told_why_they_failed(app: Application) {
        committed_database(&app).await;
        let url = format!(
            "{}?options=-c%20default_transaction_isolation%3Drepeatable%5C%20read",
            database_url("lamport_commit")
        );
        app.resolve::<DatabaseManager>()
            .await
            .add_connection(STRICT, ConnectionConfig::new(url));
        let context = ContextName::new(format!("strict_{}", std::process::id())).unwrap();
        let tables = ContextTables::new(&context).unwrap();
        drop_tables(&tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap();
        let store = Store::postgres([(
            context.clone(),
            ContextTables {
                connection: Some(STRICT.to_owned()),
                ..tables.clone()
            },
        )])
        .unwrap();

        let mut failures = Vec::new();
        for _ in 0..20 {
            let appenders: Vec<_> = (0..10)
                .map(|_| {
                    let (store, context) = (store.clone(), context.clone());
                    laravel::task::spawn(async move {
                        let append = Append {
                            events: vec![event("A", &[])],
                            condition: None,
                            id: None,
                        };
                        store.append(&context, &append).await
                    })
                })
                .collect();
            for appender in appenders {
                if let Err(error) = appender.await.unwrap() {
                    failures.push(error);
                }
            }
            if !failures.is_empty() {
                break;
            }
        }
        drop_tables(&tables).await;

        assert_ne!(
            failures.len(),
            0,
            "appenders that wait should fail under REPEATABLE READ"
        );
        for failure in failures {
            let Error::Storage(message) = &failure else {
                panic!("unexpected {failure}");
            };
            assert!(
                message.starts_with("SQLSTATE 40001") && message.contains("needs READ COMMITTED"),
                "{message}"
            );
        }
    }
}
