//! The memory store's inbox: durable commands submitted, claimed, worked, retried, and dead,
//! by Laravel's clock, as on `PostgreSQL`.

use std::time::{Duration, SystemTime};

use lamport::{
    AppendId, Appended, Attempted, CommandError, CommandId, CommandName, CommandStatus, ContextName, DeadLetter, Error,
    Executed, Position, Store, SubmitError, Submitted, Worked,
};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

use crate::submit::{Broken, Refuse, enroll, in_memory, installed};

/// The memory test app, with two attempts a command.
fn two_attempts() -> Application {
    installed(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")))
        .with_env("LAMPORT_STORE", "memory")
        .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "2")
        .create()
}

fn at(time: &str) -> Timestamp {
    time.parse().unwrap()
}

async fn store(app: &Application) -> Store {
    (*app.resolve::<Store>().await).clone()
}

fn id(value: i64) -> CommandId {
    CommandId::new(value)
}

#[laravel::test(app = in_memory)]
async fn the_memory_store_keeps_a_command_once_per_key(_app: Application) {
    let first = lamport::submit(enroll("ada"), "req-1").await;
    let again = lamport::submit(enroll("ada"), "req-1").await;
    let other = lamport::submit(enroll("bob"), "req-1").await;

    assert_eq!(
        first,
        Ok(Submitted {
            id: id(1),
            status: CommandStatus::Pending,
            deduplicated: false,
        })
    );
    assert_eq!(
        again,
        Ok(Submitted {
            id: id(1),
            status: CommandStatus::Pending,
            deduplicated: true,
        })
    );
    assert_eq!(
        other,
        Err(SubmitError::Invalid(Error::Invalid(
            "the idempotency key req-1 was submitted before for another command".to_owned()
        )))
    );
}

#[laravel::test(app = in_memory)]
async fn the_memory_store_works_the_oldest_available_command_under_its_key(app: Application) {
    lamport::submit(enroll("ada"), "req-1").await.unwrap();
    lamport::submit(enroll("bob"), "req-2").await.unwrap();

    let first = lamport::work().await.unwrap();
    let second = lamport::work().await.unwrap();

    assert_eq!(
        first,
        Some(Worked {
            id: id(1),
            name: CommandName::new("Enroll").unwrap(),
            attempts: 1,
            outcome: Attempted::Done(Executed {
                appended: Appended {
                    first: Position::new(0),
                    next: Position::new(1),
                },
                deduplicated: false,
            }),
            settled: Some(CommandStatus::Done),
        })
    );
    assert_eq!(second.map(|worked| worked.id), Some(id(2)));
    assert_eq!(lamport::work().await, Ok(None));
    assert_eq!(
        store(&app)
            .await
            .receipt(&ContextName::default(), None, &AppendId::new("req-1").unwrap())
            .await,
        Ok(None),
        "a durable run leaves no receipt under the command's key"
    );
    assert_eq!(
        lamport::submit(enroll("ada"), "req-1")
            .await
            .map(|submitted| submitted.status),
        Ok(CommandStatus::Done)
    );
}

#[laravel::test(app = in_memory)]
async fn a_receipt_under_a_reused_key_does_not_answer_a_durable_command(app: Application) {
    lamport::execute(enroll("bob")).idempotency_key("req-1").await.unwrap();
    lamport::submit(enroll("ada"), "req-1").await.unwrap();

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(worked.settled, Some(CommandStatus::Done));
    assert!(
        matches!(&worked.outcome, Attempted::Done(executed) if !executed.deduplicated),
        "{worked:?}"
    );
    let enrolled: Vec<String> = store(&app)
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap()
        .events
        .iter()
        .flat_map(|event| event.tags.iter())
        .filter(|tag| tag.key.as_str() == "student")
        .map(|tag| tag.value.as_str().to_owned())
        .collect();
    assert_eq!(enrolled, ["bob", "ada"], "the durable command appended its own events");
}

#[laravel::test(app = in_memory)]
async fn a_claim_holds_a_memory_command_until_its_lease_runs_out(app: Application) {
    app.travel_to(at("2026-12-14T09:00:00Z"));
    lamport::submit(enroll("ada"), "req-1").await.unwrap();
    let store = store(&app).await;
    let context = ContextName::default();
    let lease = Duration::from_secs(30);

    let first = store.claim(&context, lease).await.unwrap();
    let held = store.claim(&context, lease).await.unwrap();
    app.travel_to(at("2026-12-14T09:00:29Z"));
    let still_held = store.claim(&context, lease).await.unwrap();
    app.travel_to(at("2026-12-14T09:00:30Z"));
    let again = store.claim(&context, lease).await.unwrap();

    assert_eq!(first.map(|claimed| claimed.attempts), Some(1));
    assert_eq!((held, still_held), (None, None));
    assert_eq!(again.map(|claimed| claimed.attempts), Some(2));
    assert_eq!(
        store.claim(&context, Duration::ZERO).await,
        Err(Error::Invalid("a command's lease must be longer than zero".to_owned()))
    );
}

#[laravel::test(app = in_memory)]
async fn a_rejected_memory_command_is_not_run_again(_app: Application) {
    lamport::submit(Refuse, "req-1").await.unwrap();

    let worked = lamport::work().await.unwrap().unwrap();

    assert_eq!(
        (worked.outcome, worked.settled),
        (
            Attempted::Failed(CommandError::Rejected("the course is full".to_owned())),
            Some(CommandStatus::Rejected)
        )
    );
    assert_eq!(lamport::work().await, Ok(None));
}

#[laravel::test(app = two_attempts)]
async fn a_failing_memory_command_backs_off_then_dies_with_a_dead_letter_and_can_be_retried(app: Application) {
    app.travel_to(at("2026-12-14T09:00:00Z"));
    let command = lamport::submit(Broken, "req-1").await.unwrap().id;
    let store = store(&app).await;
    let context = ContextName::default();

    let first = lamport::work().await.unwrap().unwrap();
    let waiting = lamport::work().await.unwrap();
    app.travel_to(at("2026-12-14T09:00:09Z"));
    let still_waiting = lamport::work().await.unwrap();
    app.travel_to(at("2026-12-14T09:00:10Z"));
    let last = lamport::work().await.unwrap().unwrap();

    assert_eq!(first.settled, Some(CommandStatus::Pending));
    assert_eq!((waiting, still_waiting), (None, None), "it waits its backoff");
    assert_eq!((last.attempts, last.settled), (2, Some(CommandStatus::Dead)));
    assert_eq!(
        store.dead_letters(&context).await,
        Ok(vec![DeadLetter {
            command,
            name: CommandName::new("Broken").unwrap(),
            attempts: 2,
            error: "invalid input: broken criteria".to_owned(),
            failed_at: SystemTime::try_from(at("2026-12-14T09:00:10Z")).unwrap(),
        }])
    );
    assert_eq!(
        lamport::submit(Broken, "req-1").await.map(|submitted| submitted.status),
        Ok(CommandStatus::Dead),
        "its key stays taken"
    );

    assert_eq!(store.retry(&context, command).await, Ok(true));
    assert_eq!(store.retry(&context, command).await, Ok(false), "it is no longer dead");
    assert_eq!(store.dead_letters(&context).await, Ok(Vec::new()));
    let retried = lamport::work().await.unwrap().unwrap();
    assert_eq!(
        (retried.id, retried.attempts),
        (command, 1),
        "it has all its attempts again"
    );
}

#[laravel::test(app = in_memory)]
async fn each_memory_context_has_its_own_inbox(_app: Application) {
    lamport::submit(enroll("ada"), "req-1")
        .context("billing")
        .await
        .unwrap();

    assert_eq!(lamport::work().await, Ok(None));
    assert_eq!(
        lamport::work()
            .context("billing")
            .await
            .map(|worked| worked.map(|worked| worked.settled)),
        Ok(Some(Some(CommandStatus::Done)))
    );
}
