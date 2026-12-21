//! Durable commands as the inbox stored them before they wrote their own payload: they are still
//! written byte for byte the same, and rows already waiting still run.

use lamport::{
    AppendId, Attempted, CommandError, CommandName, ContextName, Criterion, Decider, Error, Events, NewCommand,
    Payload, Position, Store, StoredEvent,
};
use laravel::testing::prelude::*;

use crate::submit::{Refuse, enroll, in_memory};

/// What the serde-derived `Enroll` wrote for `enroll("ada")`.
const ENROLL: &str = r#"{"course":"c1","student":"ada"}"#;

/// Puts a row in the default context's inbox as an earlier release wrote it.
async fn waiting(app: &Application, name: &str, payload: &str) {
    let store = app.resolve::<Store>().await;
    let row = NewCommand {
        actor: None,
        key: AppendId::new("req-1").unwrap(),
        name: CommandName::new(name).unwrap(),
        payload: Payload::from_json(payload).unwrap(),
        correlation: None,
        personal: Vec::new(),
        log_context: serde_json::Map::new(),
        trace: None,
    };
    store.submit(&ContextName::default(), &row).await.unwrap();
}

#[test]
fn a_command_is_written_byte_for_byte_as_before() {
    let key = || AppendId::new("req-1").unwrap();

    assert_eq!(
        NewCommand::from_command(&enroll("ada"), None, key())
            .unwrap()
            .payload
            .as_json(),
        ENROLL
    );
    assert_eq!(
        NewCommand::from_command(&Refuse, None, key())
            .unwrap()
            .payload
            .as_json(),
        "null"
    );
}

#[laravel::test(app = in_memory)]
async fn a_row_stored_before_still_runs(app: Application) {
    waiting(&app, "Enroll", ENROLL).await;

    let worked = lamport::work().await.unwrap().unwrap();

    assert!(matches!(worked.outcome, Attempted::Done(_)), "{:?}", worked.outcome);
}

#[laravel::test(app = in_memory)]
async fn a_field_less_row_stored_before_still_runs(app: Application) {
    waiting(&app, "Refuse", "null").await;

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(
        worked.outcome,
        Attempted::Failed(CommandError::Rejected("the course is full".to_owned()))
    );
}

/// What [`Remind`] appends, showing the fields it was run with.
#[lamport::event]
#[derive(PartialEq)]
struct Reminded {
    #[tag]
    student: String,
    note: Option<String>,
    urgent: bool,
}

/// A command whose rows were stored as `{"student":..}`, before a field was renamed and two
/// were added.
#[lamport::command]
pub struct Remind {
    #[lamport(rename = "student")]
    learner: String,
    note: Option<String>,
    #[lamport(default)]
    urgent: bool,
}

impl Decider for Remind {
    const NAME: &'static str = "Remind";
    type State = ();
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(Vec::new())
    }

    fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
        Ok(())
    }

    fn decide(&self, (): &()) -> Result<Events, String> {
        Ok(Events::one(&Reminded {
            student: self.learner.clone(),
            note: self.note.clone(),
            urgent: self.urgent,
        }))
    }
}

/// The events [`Remind`] appended to the default context.
async fn reminded(app: &Application) -> Vec<Reminded> {
    let store = app.resolve::<Store>().await;
    let read = store
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap();
    read.events
        .iter()
        .filter_map(|event| event.decode::<Reminded>().unwrap())
        .collect()
}

#[laravel::test(app = in_memory)]
async fn a_waiting_command_reads_a_renamed_field_and_fields_added_since(app: Application) {
    waiting(&app, "Remind", r#"{"student":"ada"}"#).await;

    let worked = lamport::work().await.unwrap().unwrap();

    assert!(matches!(worked.outcome, Attempted::Done(_)), "{:?}", worked.outcome);
    assert_eq!(
        reminded(&app).await,
        [Reminded {
            student: "ada".to_owned(),
            note: None,
            urgent: false,
        }]
    );
}

#[laravel::test(app = in_memory)]
async fn a_waiting_command_that_does_not_decode_fails_naming_the_field_not_its_value(app: Application) {
    waiting(&app, "Remind", r#"{"student":"ada","urgent":"secret"}"#).await;

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(
        worked.outcome,
        Attempted::Failed(CommandError::Failed(Error::Invalid(
            "its payload does not decode: the field `urgent` of `Remind` does not fit its type (data error)".to_owned()
        )))
    );
    assert_eq!(reminded(&app).await, []);
}

mod slow {
    /// Compiles each case with cargo, so it runs with the slow tests.
    #[test]
    fn the_durable_derive_and_add_command_refuse_what_they_cannot_keep() {
        trybuild::TestCases::new().compile_fail("tests/ui/durable/*.rs");
    }
}
