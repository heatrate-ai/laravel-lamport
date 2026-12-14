//! `lamport::work`: a claimed durable command run, and marked done, in one transaction.

use lamport::Error;
use laravel::testing::prelude::*;

use crate::submit::in_memory;

#[laravel::test(app = in_memory)]
async fn the_memory_store_has_no_inbox_to_work(_app: Application) {
    let worked = lamport::work().await;

    assert_eq!(
        worked,
        Err(Error::Unsupported(
            "durable commands need the PostgreSQL store".to_owned()
        ))
    );
}

mod slow {
    use std::time::Duration;

    use lamport::{
        Append, AppendId, Appended, Attempted, CommandError, CommandName, CommandStatus, ContextName, Error, Executed,
        Position, Store, Worked,
    };
    use laravel::db;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use crate::submit::enroll;
    use crate::submit::slow::on_postgres;
    use crate::support::event;

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    async fn store(app: &Application) -> Store {
        (*app.resolve::<Store>().await).clone()
    }

    fn default() -> ContextName {
        ContextName::default()
    }

    /// The names of the events in `context`, with their students, in order.
    async fn events(store: &Store, context: &ContextName) -> Vec<(String, String)> {
        store
            .read(context, &[], Position::ZERO, None)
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

    /// The status and attempts of the command under `key`.
    async fn command(key: &str) -> (String, i32) {
        db::query!("SELECT status, attempts FROM lamport_commands WHERE idempotency_key = {key}")
            .select_one_as::<(String, i32)>()
            .await
            .unwrap()
            .unwrap()
    }

    fn executed(first: u64, next: u64) -> Attempted<Executed, CommandError<String>> {
        Attempted::Done(Executed {
            appended: Appended {
                first: Position::new(first),
                next: Position::new(next),
            },
            deduplicated: false,
        })
    }

    #[laravel::test(app = on_postgres)]
    async fn an_empty_inbox_has_no_command_to_work(_app: Application) {
        assert_eq!(lamport::work().await, Ok(None));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_worked_command_appends_its_events_under_its_key_and_is_marked_done(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        app.travel_to(at("2026-12-14T09:00:05Z"));
        let store = store(&app).await;

        let worked = lamport::work().await.unwrap();

        assert_eq!(
            worked,
            Some(Worked {
                id,
                name: CommandName::new("Enroll").unwrap(),
                attempts: 1,
                outcome: executed(0, 1),
                settled: Some(CommandStatus::Done),
            })
        );
        assert_eq!(
            events(&store, &default()).await,
            [("Enrolled".to_owned(), "ada".to_owned())]
        );
        assert_eq!(
            store
                .receipt(&default(), &AppendId::new("req-1").unwrap())
                .await
                .unwrap(),
            Some(Appended {
                first: Position::new(0),
                next: Position::new(1),
            }),
            "the append is made under the command's idempotency key"
        );
        let (status, released) = db::query!(
            "SELECT status, locked_until IS NULL AND updated_at = '2026-12-14T09:00:05Z' FROM lamport_commands"
        )
        .select_one_as::<(String, bool)>()
        .await
        .unwrap()
        .unwrap();
        assert_eq!(status, "done");
        assert!(released, "its lease released, at Laravel's now");
        assert_eq!(lamport::work().await, Ok(None), "a done command is not worked again");
    }

    #[laravel::test(app = on_postgres)]
    async fn a_failed_attempt_rolls_back_what_it_appended_and_leaves_the_command_pending(app: Application) {
        lamport::submit(enroll("ada"), "req-1").await.unwrap();
        let store = store(&app).await;
        let claimed = store.claim(&default(), Duration::from_secs(30)).await.unwrap().unwrap();

        let attempted = store
            .complete(&default(), &claimed, async || {
                store
                    .append(
                        &default(),
                        &Append {
                            events: vec![event("Enrolled", &[("student", "ada")])],
                            condition: None,
                            id: None,
                        },
                    )
                    .await
                    .unwrap();
                Err::<(), _>("refused")
            })
            .await
            .unwrap();

        assert_eq!(attempted, Attempted::Failed("refused"));
        assert_eq!(events(&store, &default()).await, []);
        assert_eq!(command("req-1").await, ("pending".to_owned(), 1));
    }

    #[laravel::test(app = on_postgres)]
    async fn an_attempt_whose_lease_another_worker_took_over_rolls_back(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        lamport::submit(enroll("ada"), "req-1").await.unwrap();
        let store = store(&app).await;
        let stale = store.claim(&default(), Duration::from_secs(30)).await.unwrap().unwrap();
        app.travel_to(at("2026-12-14T09:00:30Z"));
        let taken_over = lamport::work().await.unwrap().unwrap();

        let attempted = store
            .complete(&default(), &stale, async || {
                store
                    .append(
                        &default(),
                        &Append {
                            events: vec![event("Enrolled", &[("student", "grace")])],
                            condition: None,
                            id: None,
                        },
                    )
                    .await
            })
            .await
            .unwrap();

        assert_eq!((taken_over.attempts, taken_over.outcome), (2, executed(0, 1)));
        assert_eq!(attempted, Attempted::LeaseLost);
        assert_eq!(
            events(&store, &default()).await,
            [("Enrolled".to_owned(), "ada".to_owned())],
            "only the attempt that holds the claim appends"
        );
        assert_eq!(command("req-1").await, ("done".to_owned(), 2));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_command_that_does_not_decode_or_has_no_registered_name_fails_and_stays_pending(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        lamport::submit(enroll("ada"), "req-1").await.unwrap();
        db::query!(r#"UPDATE lamport_commands SET payload = '{{"course":1}}'"#)
            .statement()
            .await
            .unwrap();

        let undecodable = lamport::work().await.unwrap().unwrap().outcome;
        db::query!("UPDATE lamport_commands SET name = 'Unknown'")
            .statement()
            .await
            .unwrap();
        app.travel_to(at("2026-12-14T09:01:00Z"));
        let unknown = lamport::work().await.unwrap().unwrap().outcome;

        assert_eq!(
            undecodable,
            Attempted::Failed(CommandError::Failed(Error::Invalid(
                "the command `Enroll` does not decode from its payload (Data error)".to_owned()
            )))
        );
        assert_eq!(
            unknown,
            Attempted::Failed(CommandError::Failed(Error::Invalid(
                "no durable command named `Unknown` is registered".to_owned()
            )))
        );
        assert_eq!(command("req-1").await, ("pending".to_owned(), 2));
        assert_eq!(events(&store(&app).await, &default()).await, []);
    }

    #[laravel::test(app = on_postgres)]
    async fn work_takes_from_the_inbox_of_the_context_it_names(app: Application) {
        lamport::submit(enroll("ada"), "req-1")
            .context("billing")
            .await
            .unwrap();
        let billing = ContextName::new("billing").unwrap();

        let from_default = lamport::work().await.unwrap();
        let from_billing = lamport::work()
            .context("billing")
            .await
            .unwrap()
            .map(|worked| worked.outcome);

        assert_eq!(from_default, None);
        assert_eq!(from_billing, Some(executed(0, 1)));
        assert_eq!(
            events(&store(&app).await, &billing).await,
            [("Enrolled".to_owned(), "ada".to_owned())]
        );
    }

    #[laravel::test(app = crate::support::committing)]
    async fn on_a_committing_database_the_append_commits_with_the_completion_or_not_at_all(app: Application) {
        use lamport::{ContextTables, NewCommand};

        use crate::support::committed::{COMMITTED, committed_database, drop_tables};

        committed_database(&app).await;
        // Each process has a context of its own, so runs at once never drop each other's tables.
        let context = ContextName::new(format!("work_commit_{}", std::process::id())).unwrap();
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
        let append = |student: &'static str| Append {
            events: vec![event("Enrolled", &[("student", student)])],
            condition: None,
            id: None,
        };
        for student in ["ada", "grace"] {
            let command = NewCommand::from_command(&enroll(student), AppendId::new(format!("req-{student}")).unwrap());
            store.submit(&context, &command.unwrap()).await.unwrap();
        }
        let lease = Duration::from_secs(30);

        let ada = store.claim(&context, lease).await.unwrap().unwrap();
        let failed = store
            .complete(&context, &ada, async || {
                store.append(&context, &append("ada")).await.unwrap();
                Err::<(), _>("refused")
            })
            .await
            .unwrap();
        let grace = store.claim(&context, lease).await.unwrap().unwrap();
        let done = store
            .complete(&context, &grace, async || {
                store.append(&context, &append("grace")).await
            })
            .await
            .unwrap();

        assert_eq!(failed, Attempted::Failed("refused"));
        assert!(matches!(done, Attempted::Done(_)), "{done:?}");
        assert_eq!(
            events(&store, &context).await,
            [("Enrolled".to_owned(), "grace".to_owned())],
            "the failed attempt's append rolled back on the committing connection"
        );
        let statuses = db::connection(COMMITTED)
            .unwrap()
            .query(db::AssertSqlSafe(format!(
                r#"SELECT status FROM "{}" ORDER BY id"#,
                tables.commands
            )))
            .select_as::<(String,)>()
            .await
            .unwrap();
        assert_eq!(statuses, [("pending".to_owned(),), ("done".to_owned(),)]);
        drop_tables(&tables).await;
    }
}
