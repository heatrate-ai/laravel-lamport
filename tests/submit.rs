//! `lamport::submit`: a durable command in the inbox, once per idempotency key.

use lamport::config::Lamport;
use lamport::{
    Command, Criterion, Error, EventName, Events, LamportServiceProvider, RegistersCommands, StoredEvent, SubmitError,
    Tag,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;

/// A student enrolled in a course.
#[derive(lamport::Event)]
struct Enrolled {
    #[tag]
    course: String,
    #[tag]
    student: String,
}

/// Enrolls a student, durably. It has no `Debug`, so every path it runs through, `submit`,
/// `work`, and `execute`, shows that Lamport never formats a command with it.
#[derive(lamport::DurableCommand)]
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

impl Command for Enroll {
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
#[derive(Debug, lamport::DurableCommand)]
pub struct Refuse;

impl Command for Refuse {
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
#[derive(Debug, lamport::DurableCommand)]
pub struct Broken;

impl Command for Broken {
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
#[derive(Debug, lamport::DurableCommand)]
struct Forgotten;

impl Command for Forgotten {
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
        key: lamport::AppendId::new("req-1").unwrap(),
        name: lamport::CommandName::new("Tally").unwrap(),
        payload: lamport::Payload::from_json(payload).unwrap(),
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
    async fn of_twenty_submissions_racing_on_one_key_exactly_one_stores_the_command_a_hundred_times(app: Application) {
        use lamport::{AppendId, ContextName, ContextTables, NewCommand, Store};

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
            let command =
                NewCommand::from_command(&enroll("ada"), AppendId::new(format!("req-{round}")).unwrap()).unwrap();
            let submitters: Vec<_> = (0..20)
                .map(|_| {
                    let (store, context, command) = (store.clone(), context.clone(), command.clone());
                    laravel::task::spawn(async move { store.submit(&context, &command).await })
                })
                .collect();

            let mut answers = Vec::new();
            for submitter in submitters {
                answers.push(submitter.await.unwrap().unwrap());
            }
            let stored = answers.iter().filter(|answer| !answer.deduplicated).count();
            assert_eq!(stored, 1, "round {round}: {answers:?}");
            assert!(
                answers
                    .iter()
                    .all(|answer| answer.id == answers[0].id && answer.status == CommandStatus::Pending),
                "round {round}: {answers:?}"
            );
        }

        drop_tables(&tables).await;
    }
}
