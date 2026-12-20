//! `lamport::testing::fake`'s inbox: what the application submitted, working it, and what died.

use std::panic::{AssertUnwindSafe, catch_unwind};

use lamport::testing::{SubmittedCommand, fake};
use lamport::{AppendId, Causation, CommandId, CommandName, CommandStatus, Payload};
use laravel::context;
use laravel::testing::prelude::*;

use crate::submit::{Broken, Enroll, Enrolled, Refuse, enroll, in_memory, installed};

/// The memory test app, with one attempt a command, so a failure makes it dead at once.
fn one_attempt() -> Application {
    installed(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")))
        .with_env("LAMPORT_STORE", "memory")
        .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "1")
        .create()
}

/// Returns the message of the panic `check` raises.
fn failure(check: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(check)).expect_err("the assertion should have failed");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
        .unwrap_or_default()
}

#[laravel::test(app = in_memory)]
async fn the_fake_sees_what_the_application_submitted(app: Application) {
    let lamport = fake(&app);
    assert_eq!(
        failure(|| {
            lamport.assert_submitted::<Enroll>();
        }),
        "expected a submitted `Enroll`, but the application submitted nothing"
    );

    lamport::submit(enroll("ada"), "req-1").await.unwrap();

    lamport
        .assert_submitted::<Enroll>()
        .assert_submitted_with_key::<Enroll>("req-1");
    assert_eq!(
        lamport.submitted(),
        [SubmittedCommand {
            id: CommandId::new(1),
            actor: None,
            key: AppendId::new("req-1").unwrap(),
            name: CommandName::new("Enroll").unwrap(),
            payload: Payload::from_json(r#"{"course":"c1","student":"ada"}"#).unwrap(),
            status: CommandStatus::Pending,
            attempts: 0,
        }]
    );
    assert_eq!(
        failure(|| {
            lamport.assert_submitted::<Refuse>();
        }),
        "expected a submitted `Refuse`, but the application submitted `Enroll` under req-1 (pending)"
    );
    assert_eq!(
        failure(|| {
            lamport.assert_submitted_with_key::<Enroll>("req-2");
        }),
        "expected `Enroll` submitted under req-2, but the application submitted `Enroll` under req-1 (pending)"
    );
}

#[laravel::test(app = in_memory)]
async fn the_fake_works_the_inbox_until_no_command_is_available(app: Application) {
    let lamport = fake(&app);
    lamport::submit(enroll("ada"), "req-1").await.unwrap();
    lamport::submit(Refuse, "req-2").await.unwrap();
    lamport::submit(enroll("bob"), "req-3").await.unwrap();

    let worked = lamport.work().await;

    assert_eq!(
        worked.iter().map(|worked| worked.settled).collect::<Vec<_>>(),
        [
            Some(CommandStatus::Done),
            Some(CommandStatus::Rejected),
            Some(CommandStatus::Done)
        ]
    );
    lamport
        .assert_appended_tagged("student", "ada")
        .assert_appended_tagged("student", "bob");
    assert_eq!(
        lamport
            .submitted()
            .iter()
            .map(|command| command.status)
            .collect::<Vec<_>>(),
        [CommandStatus::Done, CommandStatus::Rejected, CommandStatus::Done]
    );
    assert_eq!(lamport.work().await, [], "nothing is left to work");
}

#[laravel::test(app = in_memory)]
async fn a_durable_commands_events_are_by_the_user_who_submitted_it(app: Application) {
    let lamport = fake(&app);
    app.scope(async || {
        context::add_hidden("lamport.actor", "7");
        lamport::submit(enroll("ada"), "req-1").await.unwrap();
    })
    .await;

    lamport.work().await;

    lamport.assert_appended_by::<Enrolled>(7);
    assert_eq!(
        lamport.appended()[0].metadata.causation,
        Some(Causation {
            command: CommandName::new("Enroll").unwrap(),
            id: Some(CommandId::new(1)),
        })
    );
}

#[laravel::test(app = one_attempt)]
async fn the_fake_sees_which_commands_are_dead(app: Application) {
    let lamport = fake(&app);
    assert_eq!(
        failure(|| {
            lamport.assert_dead_lettered::<Broken>();
        }),
        "expected a dead `Broken`, but no command is dead"
    );
    lamport::submit(Broken, "req-1").await.unwrap();

    lamport.work().await;

    lamport.assert_dead_lettered::<Broken>();
    assert_eq!(
        failure(|| {
            lamport.assert_dead_lettered::<Enroll>();
        }),
        "expected a dead `Enroll`, but the dead commands are `Broken` 1 (invalid input: broken criteria)"
    );
}
