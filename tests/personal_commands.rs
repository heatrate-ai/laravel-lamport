//! Durable commands with personal data: the inbox keeps it apart, a worker runs the command with
//! it, and a command whose subject was erased before it ran settles as dead.

use lamport::{
    Append, Attempted, CommandStatus, ContextName, Criterion, Decider, EventName, Events, NewCommand, Personal,
    Position, RegistersCommands, Store, StoredEvent, Tag,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;

/// A student registered, with their email as personal data.
#[lamport::event]
#[derive(PartialEq)]
pub struct Registered {
    #[tag]
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}

/// Registers a student, durably, with their email as personal data.
#[lamport::command]
pub struct Register {
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}

impl Decider for Register {
    const NAME: &'static str = "Register";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new("Registered")?],
            tags: vec![Tag::new("student", &self.student)?],
        }])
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

pub fn register(student: &str) -> Register {
    Register {
        student: student.to_owned(),
        email: format!("{student}@example.com").into(),
    }
}

/// Installs Lamport with `Register` on `builder`.
pub fn registering(builder: ApplicationBuilder) -> ApplicationBuilder {
    crate::submit::installed(builder).with_services(|app| {
        app.lamport_commands().add_command::<Register>();
    })
}

fn in_memory() -> Application {
    registering(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

/// The registrations of the default context, read through `app`'s store.
pub async fn registrations(app: &Application) -> Vec<Registered> {
    app.resolve::<Store>()
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap()
        .events
        .iter()
        .filter_map(|event| event.decode::<Registered>().unwrap())
        .collect()
}

#[test]
fn a_command_keeps_its_personal_fields_apart_with_their_subject() {
    let command = NewCommand::from_command(&register("ada"), None, lamport::AppendId::new("req-1").unwrap()).unwrap();

    assert_eq!(command.payload.as_json(), r#"{"student":"ada"}"#);
    assert_eq!(command.personal.len(), 1);
    assert_eq!(command.personal[0].subject, Tag::new("student", "ada").unwrap());
    assert_eq!(command.personal[0].fields.as_json(), r#"{"email":"ada@example.com"}"#);
}

pub async fn a_command_runs_with_its_personal_data(app: &Application) {
    lamport::submit(register("ada"), "req-1").await.unwrap();

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(worked.settled, Some(CommandStatus::Done));
    assert_eq!(
        registrations(app).await,
        [Registered {
            student: "ada".to_owned(),
            email: "ada@example.com".to_owned().into(),
        }]
    );
}

pub async fn a_command_whose_subject_was_erased_first_settles_as_dead(app: &Application) {
    let id = lamport::submit(register("ada"), "req-1").await.unwrap().id;
    lamport::erase(Tag::new("student", "ada").unwrap()).await.unwrap();

    let worked = lamport::work().await.unwrap().unwrap();

    let dead = app
        .resolve::<Store>()
        .await
        .dead_letters(&ContextName::default())
        .await
        .unwrap();
    assert_eq!(worked.settled, Some(CommandStatus::Dead));
    assert_eq!(
        dead.iter()
            .map(|letter| (letter.command, letter.error.as_str()))
            .collect::<Vec<_>>(),
        [(
            id,
            "the personal data of its subject `student` was erased before it ran"
        )]
    );
    assert_eq!(registrations(app).await, []);
}

/// Claims Ada's registration, erases her, and only then runs it, as a worker that is slower than
/// the erase; returns how the attempt ended.
async fn erased_while_running(app: &Application) -> Attempted<(), lamport::Error> {
    let (store, context) = (app.resolve::<Store>().await, ContextName::default());
    lamport::submit(register("ada"), "req-1").await.unwrap();
    let lease = std::time::Duration::from_mins(1);
    let claimed = store.claim(&context, lease).await.unwrap().unwrap();
    let command: Register = lamport::Command::decode(&claimed.payload).unwrap();
    lamport::erase(Tag::new("student", "ada").unwrap()).await.unwrap();

    store
        .complete(&context, &claimed, async || {
            let append = Append {
                events: command.decide(&()).unwrap().into_new_events()?,
                ..Append::default()
            };
            store.append(&context, &append).await.map(|_| ())
        })
        .await
        .unwrap()
}

pub async fn a_command_whose_subject_is_erased_while_it_runs_stores_none_of_their_data(app: &Application) {
    erased_while_running(app).await;

    let emails = registrations(app).await.into_iter().map(|registered| registered.email);
    assert_eq!(
        emails.filter_map(Personal::into_known).collect::<Vec<_>>(),
        Vec::<String>::new()
    );
}

pub async fn a_repeated_submission_must_repeat_its_personal_data(_app: &Application) {
    let first = lamport::submit(register("ada"), "req-1").await.unwrap();

    let repeated = lamport::submit(register("ada"), "req-1").await.unwrap();
    let changed = lamport::submit(
        Register {
            email: "ada@example.org".to_owned().into(),
            ..register("ada")
        },
        "req-1",
    )
    .await
    .map(|submitted| submitted.id);

    assert_eq!((repeated.id, repeated.deduplicated), (first.id, true));
    assert_eq!(
        changed.map_err(|error| error.to_string()),
        Err("invalid input: the idempotency key req-1 was submitted before for another command".to_owned())
    );
}

macro_rules! on_both_stores {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(
                #[laravel::test(app = super::in_memory)]
                async fn $name(app: laravel::Application) {
                    super::$name(&app).await;
                }
            )*
        }

        mod slow {
            $(
                #[laravel::test(app = on_postgres)]
                async fn $name(app: laravel::Application) {
                    super::$name(&app).await;
                }
            )*

            pub fn on_postgres() -> laravel::Application {
                super::registering(crate::support::configure()).create()
            }
        }
    };
}

on_both_stores!(
    a_command_runs_with_its_personal_data,
    a_command_whose_subject_was_erased_first_settles_as_dead,
    a_command_whose_subject_is_erased_while_it_runs_stores_none_of_their_data,
    a_repeated_submission_must_repeat_its_personal_data,
);

mod rolled_back {
    mod slow {
        use lamport::{Attempted, TagKey};
        use laravel::testing::prelude::*;

        #[laravel::test(app = crate::personal_commands::slow::on_postgres)]
        async fn an_attempt_whose_subject_was_erased_meanwhile_rolls_back(app: Application) {
            let ended = crate::personal_commands::erased_while_running(&app).await;

            assert_eq!(ended, Attempted::Erased(TagKey::new("student").unwrap()));
            assert_eq!(crate::personal_commands::registrations(&app).await, []);
        }
    }
}

mod kept {
    mod slow {
        use laravel::db;
        use laravel::testing::prelude::*;

        use super::super::slow::on_postgres;

        #[laravel::test(app = on_postgres)]
        async fn the_inbox_keeps_a_commands_personal_data_apart(_app: Application) {
            lamport::submit(super::super::register("ada"), "req-1").await.unwrap();

            let rows = db::query!(
                "SELECT c.payload::text, p.fields::text FROM lamport_commands c \
                 JOIN lamport_personal p ON p.reference = c.reference"
            )
            .select_as::<(String, String)>()
            .await
            .unwrap();

            assert_eq!(
                rows,
                [(
                    r#"{"student":"ada"}"#.to_owned(),
                    r#"{"email":"ada@example.com"}"#.to_owned()
                )]
            );
        }
    }
}

mod on_another_connection {
    mod slow {
        use lamport::{ContextName, ContextTables, Store, TableName};
        use laravel::db;
        use laravel::testing::prelude::*;

        use crate::support::committed::{COMMITTED, committed_database};

        /// Personal tables of this test process, so test processes running at once never meet.
        fn table(suffix: &str) -> String {
            format!("waiting_{}_{suffix}", std::process::id())
        }

        fn apart() -> Application {
            super::super::registering(crate::support::configure())
                .with_env("LAMPORT_PERSONAL_CONNECTION", COMMITTED)
                .with_env("LAMPORT_PERSONAL_TABLE", table("personal"))
                .with_env("LAMPORT_ERASURES_TABLE", table("erasures"))
                .create()
        }

        fn tables() -> ContextTables {
            ContextTables {
                personal_connection: Some(COMMITTED.to_owned()),
                personal: TableName::new(table("personal")).unwrap(),
                erasures: TableName::new(table("erasures")).unwrap(),
                ..ContextTables::new(&ContextName::default()).unwrap()
            }
        }

        async fn personal_tables(app: &Application, create: bool) {
            committed_database(app).await;
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| {
                    lamport::drop_personal_tables(tx, &tables()).await?;
                    if create {
                        lamport::create_personal_tables(tx, &tables()).await?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }

        #[laravel::test(app = apart)]
        async fn a_command_waiting_past_the_hour_keeps_its_data_through_a_prune(app: Application) {
            personal_tables(&app, true).await;
            lamport::submit(super::super::register("ada"), "req-1").await.unwrap();
            app.travel(2.hours());

            let pruned = app
                .resolve::<Store>()
                .await
                .prune_personal(std::time::Duration::from_hours(1))
                .await;
            let worked = lamport::work().await.unwrap().unwrap();

            assert_eq!(pruned, Ok(0));
            assert_eq!(worked.settled, Some(lamport::CommandStatus::Done));
            assert_eq!(super::super::registrations(&app).await.len(), 1);
            personal_tables(&app, false).await;
        }

        /// The personal rows on the connection apart.
        async fn kept_apart() -> Option<i64> {
            db::connection(COMMITTED)
                .unwrap()
                .query(db::AssertSqlSafe(format!(
                    r#"SELECT count(*) FROM "{}""#,
                    table("personal")
                )))
                .scalar::<i64>()
                .await
                .unwrap()
        }

        #[laravel::test(app = apart)]
        async fn a_pruned_commands_personal_data_is_left_for_the_prune_of_personal_data(app: Application) {
            personal_tables(&app, true).await;
            lamport::submit(super::super::register("ada"), "req-1").await.unwrap();
            lamport::work().await.unwrap().unwrap();
            assert_eq!(kept_apart().await, Some(2), "the command's and its event's");
            app.travel(2.days());
            let store = app.resolve::<Store>().await;

            let commands = store.prune_commands(std::time::Duration::from_hours(24)).await;
            let personal = store.prune_personal(std::time::Duration::from_hours(1)).await;

            assert_eq!((commands, personal), (Ok(1), Ok(1)));
            assert_eq!(kept_apart().await, Some(1));
            assert_eq!(super::super::registrations(&app).await.len(), 1);
            personal_tables(&app, false).await;
        }
    }
}
