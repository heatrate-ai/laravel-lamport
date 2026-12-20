//! `lamport::work`: a claimed durable command run, and marked done, in one transaction, as the
//! request that submitted it.

use lamport::{
    Actor, Causation, CommandName, ContextName, CorrelationId, Criterion, Decider, Events, Metadata, Position, Store,
    StoredEvent,
};
use laravel::context;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

use crate::submit::{Broken, in_memory};

/// What a command's attempt found in Laravel's context.
#[derive(Debug, PartialEq, lamport::Event)]
struct Observed {
    logged: Value,
    actor: Option<String>,
}

/// Records what its attempt finds in Laravel's context, and leaves a value there.
#[derive(lamport::Command)]
pub struct Observe;

impl Decider for Observe {
    const NAME: &'static str = "Observe";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        let observed = Observed {
            logged: context::all().into(),
            actor: lamport::actor().map(|actor| actor.to_string()),
        };
        context::add("left-behind", true);
        Ok(Events::one(&observed))
    }
}

/// Makes the current context that of the request `id`, sent by `actor` in `tenant`.
fn in_request(id: &str, actor: &str, tenant: &str) {
    context::add_hidden("lamport.actor", actor);
    context::add_hidden("lamport.correlation", id);
    context::add("tenant", tenant);
}

/// Returns the metadata of an event that `command`, the inbox's `id`, appended.
fn caused_by(command: &str, id: lamport::CommandId) -> Metadata {
    Metadata {
        causation: Some(Causation {
            command: CommandName::new(command).unwrap(),
            id: Some(id),
        }),
        ..Metadata::default()
    }
}

/// Returns every event `Observe` appended, with its metadata.
async fn observed(app: &Application) -> Vec<(Observed, Metadata)> {
    let store = app.resolve::<Store>().await;
    let read = store.read(&ContextName::default(), &[], Position::ZERO, None).await;
    read.unwrap()
        .events
        .into_iter()
        .map(|event| (event.decode::<Observed>().unwrap().unwrap(), event.metadata))
        .collect()
}

/// Submitted in a request and run by a worker, a command's events say who sent the request, its
/// id, and the inbox's id of the command, and its attempt has the request's logged values.
async fn an_attempt_runs_as_the_request_that_submitted_its_command(app: Application) {
    let sent = app
        .scope(async || {
            in_request("req-1", "7", "acme");
            lamport::submit(Observe, "key-1").await.unwrap()
        })
        .await;
    let anonymous = app
        .scope(async || lamport::submit(Observe, "key-1").await.unwrap())
        .await;

    app.scope(async || {
        lamport::work().await.unwrap().unwrap();
        lamport::work().await.unwrap().unwrap();
    })
    .await;

    assert_eq!(
        observed(&app).await,
        [
            (
                Observed {
                    logged: json!({ "tenant": "acme" }),
                    actor: Some("7".to_owned()),
                },
                Metadata {
                    actor: Some(Actor::new("7").unwrap()),
                    correlation: Some(CorrelationId::new("req-1").unwrap()),
                    ..caused_by("Observe", sent.id)
                }
            ),
            (
                Observed {
                    logged: json!({}),
                    actor: None,
                },
                caused_by("Observe", anonymous.id)
            ),
        ]
    );
}

/// A worker's own values are not a command's, and are there again once its attempt ends, however
/// it ends.
async fn a_worker_has_its_own_context_again_after_each_attempt(app: Application) {
    app.scope(async || {
        in_request("req-1", "7", "acme");
        lamport::submit(Observe, "key-1").await.unwrap();
        lamport::submit(Broken, "key-2").await.unwrap();
    })
    .await;

    app.scope(async || {
        in_request("req-2", "8", "umbrella");
        context::add("worker", "w1");

        for status in [lamport::CommandStatus::Done, lamport::CommandStatus::Pending] {
            let worked = lamport::work().await.unwrap().unwrap();

            assert_eq!(worked.settled, Some(status));
            assert_eq!(
                Value::from(context::all()),
                json!({ "tenant": "umbrella", "worker": "w1" })
            );
            assert_eq!(lamport::actor(), Some(Actor::new("8").unwrap()));
            assert_eq!(
                context::get_hidden::<String>("lamport.correlation").as_deref(),
                Some("req-2")
            );
        }
    })
    .await;

    let observed = observed(&app).await;
    assert_eq!(observed[0].0.logged, json!({ "tenant": "acme" }));
}

/// A client's retry is a new request, which submits nothing.
async fn a_command_submitted_again_runs_as_its_first_request(app: Application) {
    for (request, deduplicated) in [("req-1", false), ("req-2", true)] {
        let submitted = app
            .scope(async || {
                in_request(request, "7", request);
                lamport::submit(Observe, "key-1").await.unwrap()
            })
            .await;
        assert_eq!(submitted.deduplicated, deduplicated);
    }

    app.scope(async || lamport::work().await.unwrap().unwrap()).await;

    let observed = observed(&app).await;
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].0.logged, json!({ "tenant": "req-1" }));
    assert_eq!(observed[0].1.correlation, Some(CorrelationId::new("req-1").unwrap()));
}

#[laravel::test(app = in_memory)]
async fn a_memory_attempt_runs_as_the_request_that_submitted_its_command(app: Application) {
    an_attempt_runs_as_the_request_that_submitted_its_command(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_worker_has_its_own_context_again_after_each_attempt(app: Application) {
    a_worker_has_its_own_context_again_after_each_attempt(app).await;
}

#[laravel::test(app = in_memory)]
async fn a_memory_command_submitted_again_runs_as_its_first_request(app: Application) {
    a_command_submitted_again_runs_as_its_first_request(app).await;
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
    async fn an_attempt_runs_as_the_request_that_submitted_its_command(app: Application) {
        super::an_attempt_runs_as_the_request_that_submitted_its_command(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_worker_has_its_own_context_again_after_each_attempt(app: Application) {
        super::a_worker_has_its_own_context_again_after_each_attempt(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_command_submitted_again_runs_as_its_first_request(app: Application) {
        super::a_command_submitted_again_runs_as_its_first_request(app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn an_empty_inbox_has_no_command_to_work(_app: Application) {
        assert_eq!(lamport::work().await, Ok(None));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_worked_command_appends_its_events_and_is_marked_done(app: Application) {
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
                .receipt(&default(), None, &AppendId::new("req-1").unwrap())
                .await
                .unwrap(),
            None,
            "a durable run leaves no receipt: the transaction that marks it done makes it once"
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
                            ..Append::default()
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
                            ..Append::default()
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
                "its payload does not decode: the field `course` of `Enroll` does not fit its type (data error)"
                    .to_owned()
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
            ..Append::default()
        };
        for student in ["ada", "grace"] {
            let command =
                NewCommand::from_command(&enroll(student), None, AppendId::new(format!("req-{student}")).unwrap());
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
