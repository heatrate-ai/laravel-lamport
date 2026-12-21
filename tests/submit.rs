//! `lamport::submit`: a durable command in the inbox, once per idempotency key.

use lamport::config::Lamport;
use lamport::{
    Criterion, Decider, Error, EventName, Events, LamportServiceProvider, RegistersCommands, StoredEvent, SubmitError,
    Tag,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;

/// A student enrolled in a course.
#[derive(lamport::Event)]
pub struct Enrolled {
    #[tag]
    course: String,
    #[tag]
    student: String,
}

/// Enrolls a student, durably. It has no `Debug`, so every path it runs through, `submit`,
/// `work`, and `execute`, shows that Lamport never formats a command with it.
#[derive(lamport::Command)]
pub struct Enroll {
    course: String,
    student: String,
}

pub fn enroll(student: &str) -> Enroll {
    Enroll {
        course: "c1".to_owned(),
        student: student.to_owned(),
    }
}

impl Decider for Enroll {
    const NAME: &'static str = "Enroll";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new("Enrolled")?],
            tags: vec![Tag::new("student", &self.student)?],
        }])
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        Ok(Events::one(&Enrolled {
            course: self.course.clone(),
            student: self.student.clone(),
        }))
    }
}

/// Refuses, always: the course is full.
#[derive(Debug, lamport::Command)]
pub struct Refuse;

impl Decider for Refuse {
    const NAME: &'static str = "Refuse";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        Err("the course is full".to_owned())
    }
}

/// Fails, always, before it reads: its criteria break a rule.
#[derive(Debug, lamport::Command)]
pub struct Broken;

impl Decider for Broken {
    const NAME: &'static str = "Broken";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Err(Error::Invalid("broken criteria".to_owned()))
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        Ok(Events::none())
    }
}

/// A command registered, but not as durable.
#[derive(Debug, lamport::Command)]
struct Forgotten;

impl Decider for Forgotten {
    const NAME: &'static str = "Forgotten";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        Ok(Events::none())
    }
}

/// Installs Lamport in `builder`, with `Enroll`, `Refuse`, and `Broken` registered as durable and the context `billing` declared.
pub fn installed(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.lamport_commands()
                .add_command::<Enroll>()
                .add_command::<Refuse>()
                .add_command::<Broken>()
                .add_command::<crate::command_payloads::Remind>()
                .add_command::<crate::work::Observe>()
                .add::<Forgotten>();
        })
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing");
        })
}

pub fn in_memory() -> Application {
    installed(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

/// Checks that a repeat whose payload is the same JSON value in another order is the same
/// command, and one with another value is not.
pub async fn a_repeat_is_the_same_command_when_its_payload_is_the_same_json_value(store: &lamport::Store) {
    let context = lamport::ContextName::default();
    let command = |payload: &str| lamport::NewCommand {
        actor: None,
        key: lamport::AppendId::new("req-1").unwrap(),
        name: lamport::CommandName::new("Tally").unwrap(),
        payload: lamport::Payload::from_json(payload).unwrap(),
        correlation: None,
        personal: Vec::new(),
        log_context: serde_json::Map::new(),
        trace: None,
    };
    let first = store.submit(&context, &command(r#"{"ada":1,"bob":2}"#)).await.unwrap();

    let reordered = store.submit(&context, &command(r#"{"bob":2,"ada":1}"#)).await;
    let other = store.submit(&context, &command(r#"{"ada":1,"bob":3}"#)).await;

    assert_eq!(
        reordered.map(|submitted| (submitted.id, submitted.deduplicated)),
        Ok((first.id, true)),
        "the same JSON value in another order is a repeat"
    );
    assert!(matches!(other, Err(Error::Invalid(_))), "{other:?}");
}

#[laravel::test(app = in_memory)]
async fn a_memory_repeat_is_the_same_command_when_its_payload_is_the_same_json_value(app: Application) {
    a_repeat_is_the_same_command_when_its_payload_is_the_same_json_value(&*app.resolve::<lamport::Store>().await).await;
}

/// Checks that a key is its actor's own: the same command under the same key is another request
/// when another actor sends it, and the anonymous requests share one scope.
pub async fn a_key_belongs_to_the_actor_who_sent_it(store: &lamport::Store) {
    let context = lamport::ContextName::default();
    let submit = async |actor: Option<&str>, student: &str| {
        let actor = actor.map(|actor| lamport::Actor::new(actor).unwrap());
        let key = lamport::AppendId::new("req-1").unwrap();
        let command = lamport::NewCommand::from_command(&enroll(student), actor, key).unwrap();
        store.submit(&context, &command).await
    };
    let mut ids = Vec::new();

    for actor in [Some("7"), Some("8"), None] {
        let first = submit(actor, "ada").await.unwrap();
        let again = submit(actor, "ada").await.unwrap();
        let other = submit(actor, "grace").await;

        assert!(!first.deduplicated, "{actor:?} was answered from another actor's key");
        assert_eq!((again.id, again.deduplicated), (first.id, true), "{actor:?}");
        assert!(matches!(other, Err(Error::Invalid(_))), "{actor:?}: {other:?}");
        ids.push(first.id);
    }

    ids.dedup();
    assert_eq!(ids.len(), 3, "each actor has a command of their own");
}

#[laravel::test(app = in_memory)]
async fn a_memory_key_belongs_to_the_actor_who_sent_it(app: Application) {
    a_key_belongs_to_the_actor_who_sent_it(&*app.resolve::<lamport::Store>().await).await;
}

/// Checks that a command whose payload is at the limit is submitted, and one a byte over it is
/// refused and leaves its key free.
pub async fn a_command_over_the_payload_limit_is_refused(app: &Application) {
    let key = || lamport::AppendId::new("req-1").unwrap();
    let fitting = lamport::NewCommand::from_command(&enroll("ada"), None, key()).unwrap();
    let limit = fitting.payload.as_json().len();
    let store = (*app.resolve::<lamport::Store>().await).clone();
    app.swap(store.with_limits(lamport::Limits {
        max_payload_bytes: limit,
        ..lamport::Limits::default()
    }));

    let over = lamport::submit(enroll("adam"), "req-1").await;
    let fits = lamport::submit(enroll("ada"), "req-1").await;

    assert_eq!(
        over,
        Err(SubmitError::Invalid(Error::Invalid(format!(
            "the command `Enroll` has a payload of {} bytes, over the limit of {limit}",
            limit + 1
        ))))
    );
    assert_eq!(fits.map(|submitted| submitted.deduplicated), Ok(false));
}

#[laravel::test(app = in_memory)]
async fn a_memory_inbox_refuses_a_command_over_the_payload_limit(app: Application) {
    a_command_over_the_payload_limit_is_refused(&app).await;
}

/// Checks that the logged context values kept with a command have the payload's limit, measured
/// apart from it.
pub async fn logged_context_values_over_the_payload_limit_are_refused(app: &Application) {
    let store = (*app.resolve::<lamport::Store>().await).clone();
    app.swap(store.with_limits(lamport::Limits {
        max_payload_bytes: 40,
        ..lamport::Limits::default()
    }));

    // `{"search":""}` is 13 bytes.
    laravel::context::add("search", "x".repeat(40 - 13 + 1));
    let over = lamport::submit(enroll("ada"), "req-1").await;
    laravel::context::add("search", "x".repeat(40 - 13));
    let fits = lamport::submit(enroll("ada"), "req-1").await;

    assert_eq!(
        over,
        Err(SubmitError::Invalid(Error::Invalid(
            "the logged context values kept with the command `Enroll` are 41 bytes, over the limit of 40".to_owned()
        )))
    );
    assert_eq!(fits.map(|submitted| submitted.deduplicated), Ok(false));
}

#[laravel::test(app = in_memory)]
async fn a_memory_inbox_refuses_logged_context_values_over_the_payload_limit(app: Application) {
    logged_context_values_over_the_payload_limit_are_refused(&app).await;
}

#[test]
fn a_waiting_command_shows_its_name_in_debug_output_never_its_fields() {
    let executing = format!("{:?}", lamport::execute(enroll("secret-ada")).idempotency_key("req-1"));
    let submitting = format!(
        "{:?}",
        lamport::submit(enroll("secret-ada"), "req-1").context("billing")
    );

    assert_eq!(
        executing,
        r#"Execution { command: Enroll, context: None, key: Some("req-1") }"#
    );
    assert_eq!(
        submitting,
        r#"Submission { command: Enroll, key: "req-1", context: Some("billing") }"#
    );
}

#[laravel::test(app = in_memory)]
async fn a_command_not_registered_as_durable_is_refused(_app: Application) {
    let submitted = lamport::submit(Forgotten, "req-1").await;

    assert!(
        matches!(&submitted, Err(SubmitError::Failed(Error::Invalid(message)))
            if message.starts_with("the command `Forgotten` is not registered as durable")),
        "{submitted:?}"
    );
}

#[laravel::test(app = in_memory)]
async fn an_invalid_key_or_an_undeclared_context_is_refused(_app: Application) {
    let empty_key = lamport::submit(enroll("ada"), "").await;
    let undeclared = lamport::submit(enroll("ada"), "req-1").context("shop").await;

    assert_eq!(
        empty_key,
        Err(SubmitError::Invalid(Error::Invalid(
            "an append id must not be empty".to_owned()
        )))
    );
    assert_eq!(
        undeclared,
        Err(SubmitError::Failed(Error::Invalid(
            "the context `shop` is not declared".to_owned()
        )))
    );
}

#[test]
fn invalid_input_is_a_422_and_a_failure_a_500() {
    let invalid = laravel::Error::from(SubmitError::Invalid(Error::Invalid(
        "the idempotency key req-1 was submitted before for another command".to_owned(),
    )));
    let failed = laravel::Error::from(SubmitError::Failed(Error::Storage("SQLSTATE 08006".to_owned())));

    assert_eq!(
        (invalid.status(), invalid.to_string()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid input: the idempotency key req-1 was submitted before for another command".to_owned()
        )
    );
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

pub mod slow {
    use lamport::{CommandId, CommandStatus, SubmitError, Submitted};
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use super::{enroll, installed};
    use crate::support::configure;

    pub fn on_postgres() -> Application {
        installed(configure()).create()
    }

    #[laravel::test(app = on_postgres)]
    async fn a_repeat_is_the_same_command_when_its_payload_is_the_same_json_value(app: Application) {
        super::a_repeat_is_the_same_command_when_its_payload_is_the_same_json_value(
            &*app.resolve::<lamport::Store>().await,
        )
        .await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_key_belongs_to_the_actor_who_sent_it(app: Application) {
        super::a_key_belongs_to_the_actor_who_sent_it(&*app.resolve::<lamport::Store>().await).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn a_command_over_the_payload_limit_is_refused(app: Application) {
        super::a_command_over_the_payload_limit_is_refused(&app).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn logged_context_values_over_the_payload_limit_are_refused(app: Application) {
        super::logged_context_values_over_the_payload_limit_are_refused(&app).await;
    }

    /// The inbox's rows in `table`: key, name, payload, status, and attempts, by id.
    async fn rows(table: &str) -> Vec<(String, String, String, String, i32)> {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT idempotency_key, name, payload::text, status, attempts FROM {table} ORDER BY id"
            )))
            .select_as::<(String, String, String, String, i32)>()
            .await
            .unwrap()
    }

    #[laravel::test(app = on_postgres)]
    async fn a_submitted_command_waits_in_the_inbox_as_pending_from_now(app: Application) {
        let now: Timestamp = "2026-12-14T09:00:00Z".parse().unwrap();
        app.travel_to(now);

        let submitted = lamport::submit(enroll("ada"), "req-1").await.unwrap();

        assert_eq!(submitted.status, CommandStatus::Pending);
        assert!(!submitted.deduplicated);
        assert_eq!(
            rows("lamport_commands").await,
            [(
                "req-1".to_owned(),
                "Enroll".to_owned(),
                r#"{"course":"c1","student":"ada"}"#.to_owned(),
                "pending".to_owned(),
                0
            )]
        );
        let (id, timed, unleased) = db::query!(
            "SELECT id, available_at = '2026-12-14T09:00:00Z' AND created_at = available_at \
             AND updated_at = available_at, locked_until IS NULL AND last_error IS NULL AND result IS NULL \
             FROM lamport_commands"
        )
        .select_one_as::<(i64, bool, bool)>()
        .await
        .unwrap()
        .unwrap();
        assert_eq!(submitted.id, CommandId::new(id));
        assert!(timed, "available, created, and updated at Laravel's now");
        assert!(unleased, "no lease, error, or result yet");
    }

    #[laravel::test(app = on_postgres)]
    async fn a_repeat_under_the_key_is_answered_with_the_first_id_and_its_current_status(_app: Application) {
        let first = lamport::submit(enroll("ada"), "req-1").await.unwrap();

        let repeat = lamport::submit(enroll("ada"), "req-1").await.unwrap();
        db::query!("UPDATE lamport_commands SET status = 'done'")
            .statement()
            .await
            .unwrap();
        let after_it_ran = lamport::submit(enroll("ada"), "req-1").await.unwrap();

        assert_eq!(
            repeat,
            Submitted {
                id: first.id,
                status: CommandStatus::Pending,
                deduplicated: true,
            }
        );
        assert_eq!(
            after_it_ran,
            Submitted {
                id: first.id,
                status: CommandStatus::Done,
                deduplicated: true,
            }
        );
        assert_eq!(rows("lamport_commands").await.len(), 1);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_key_submitted_before_for_another_command_is_refused(_app: Application) {
        lamport::submit(enroll("ada"), "req-1").await.unwrap();

        let other = lamport::submit(enroll("grace"), "req-1").await;

        assert_eq!(
            other,
            Err(SubmitError::Invalid(lamport::Error::Invalid(
                "the idempotency key req-1 was submitted before for another command".to_owned()
            )))
        );
        let rows = rows("lamport_commands").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2, r#"{"course":"c1","student":"ada"}"#);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_command_goes_to_the_inbox_of_the_context_it_names(_app: Application) {
        lamport::submit(enroll("ada"), "req-1")
            .context("billing")
            .await
            .unwrap();

        assert_eq!(rows("billing_commands").await.len(), 1);
        assert_eq!(rows("lamport_commands").await.len(), 0);
    }

    #[laravel::test(app = crate::support::committing)]
    async fn of_twenty_submissions_racing_on_one_key_exactly_one_an_actor_stores_the_command_a_hundred_times(
        app: Application,
    ) {
        use lamport::{Actor, AppendId, ContextName, ContextTables, NewCommand, Store};

        use crate::support::committed::{COMMITTED, committed_database, drop_tables};

        committed_database(&app).await;
        // Each process has a context of its own, so runs at once never drop each other's tables.
        let context = ContextName::new(format!("submit_race_{}", std::process::id())).unwrap();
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

        for round in 0..100 {
            // The same command under the same key, from a user and from anonymous requests.
            let commands = [Some(Actor::new("7").unwrap()), None].map(|actor| {
                let key = AppendId::new(format!("req-{round}")).unwrap();
                NewCommand::from_command(&enroll("ada"), actor, key).unwrap()
            });
            let submitters: Vec<_> = (0..20)
                .map(|submitter| {
                    let (store, context, command) = (store.clone(), context.clone(), commands[submitter % 2].clone());
                    laravel::task::spawn(async move { store.submit(&context, &command).await })
                })
                .collect();

            let mut answers = [Vec::new(), Vec::new()];
            for (index, submitter) in submitters.into_iter().enumerate() {
                answers[index % 2].push(submitter.await.unwrap().unwrap());
            }
            for answers in &answers {
                let stored = answers.iter().filter(|answer| !answer.deduplicated).count();
                assert_eq!(stored, 1, "round {round}: {answers:?}");
                assert!(
                    answers
                        .iter()
                        .all(|answer| answer.id == answers[0].id && answer.status == CommandStatus::Pending),
                    "round {round}: {answers:?}"
                );
            }
            assert_ne!(answers[0][0].id, answers[1][0].id, "round {round}");
        }

        drop_tables(&tables).await;
    }
}
