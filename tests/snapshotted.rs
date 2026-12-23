//! Commands that start from a snapshot of their state and fold only the events since.

use std::fmt;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::task::{Context, Poll, Waker};

use lamport::config::Lamport;
use lamport::{
    Append, CommandError, CommandName, CommandStatus, ContextName, Criterion, Decider, Events, LamportServiceProvider,
    NewEvent, NewSnapshot, Personal, Position, RegistersCommands, Snapshots, Store, StoredEvent, Tag,
};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use serde::{Deserialize, Serialize};

use crate::support::{event, tagged};

/// How many events of the course a command saw.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Tally {
    seen: u32,
}

/// A refusal that says how many events the command saw, so a run's decision shows its state.
#[derive(Debug, PartialEq)]
pub struct Seen(u32);

impl fmt::Display for Seen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "saw {}", self.0)
    }
}

/// The criteria of the course `c1`.
fn course() -> Vec<Criterion> {
    vec![tagged(&[("course", "c1")])]
}

/// Counts the events of the course `c1`, and refuses with the count. Its state is snapshotted at
/// version `VERSION`, after `AFTER` events, or after `LAMPORT_SNAPSHOT_EVERY` for 0.
pub struct Count<const VERSION: u32, const AFTER: u32> {
    folds: Arc<AtomicU32>,
}

impl<const VERSION: u32, const AFTER: u32> Decider for Count<VERSION, AFTER> {
    const NAME: &'static str = "Count";
    type State = Tally;
    type Rejection = Seen;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(course())
    }

    fn evolve(&self, state: Tally, _: &StoredEvent) -> lamport::Result<Tally> {
        self.folds.fetch_add(1, Ordering::SeqCst);
        Ok(Tally { seen: state.seen + 1 })
    }

    fn decide(&self, state: &Tally) -> Result<Events, Seen> {
        Err(Seen(state.seen))
    }

    fn snapshots() -> Option<Snapshots<Tally>> {
        let snapshots = Snapshots::version(VERSION);
        Some(if AFTER == 0 { snapshots } else { snapshots.after(AFTER) })
    }
}

/// How many events `Counted` has folded; each test runs in a process of its own.
static COUNTED_FOLDS: AtomicU32 = AtomicU32::new(0);

/// Counts as `Count` does, as a durable command that decides nothing, at version 1 after
/// `LAMPORT_SNAPSHOT_EVERY` events.
#[derive(lamport::Command)]
pub struct Counted;

impl Decider for Counted {
    const NAME: &'static str = "Counted";
    type State = Tally;
    type Rejection = Seen;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(course())
    }

    fn evolve(&self, state: Tally, _: &StoredEvent) -> lamport::Result<Tally> {
        COUNTED_FOLDS.fetch_add(1, Ordering::SeqCst);
        Ok(Tally { seen: state.seen + 1 })
    }

    fn decide(&self, _: &Tally) -> Result<Events, Seen> {
        Ok(Events::none())
    }

    fn snapshots() -> Option<Snapshots<Tally>> {
        Some(Snapshots::version(1))
    }
}

/// Lamport with `Counted` registered, writing snapshots after 3 events.
fn installed(builder: ApplicationBuilder) -> ApplicationBuilder {
    builder
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.lamport_commands().add_command::<Counted>();
        })
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing");
        })
        .with_env("LAMPORT_SNAPSHOT_EVERY", "3")
}

/// Appends `n` events of the course `c1`, and one of another course.
async fn seated(app: &Application, n: usize) {
    let append = Append {
        events: (0..n)
            .map(|_| event("Seated", &[("course", "c1")]))
            .chain([event("Seated", &[("course", "c2")])])
            .collect(),
        ..Append::default()
    };
    app.resolve::<Store>()
        .await
        .append(&ContextName::default(), &append)
        .await
        .unwrap();
}

/// Runs `Count`, and returns how many events it saw and how many it folded.
async fn count<const VERSION: u32, const AFTER: u32>() -> (u32, u32) {
    let folds = Arc::new(AtomicU32::new(0));
    let error = lamport::execute(Count::<VERSION, AFTER> {
        folds: Arc::clone(&folds),
    })
    .await
    .unwrap_err();
    let CommandError::Rejected(Seen(seen)) = error else {
        panic!("Count refuses, not {error:?}");
    };
    (seen, folds.load(Ordering::SeqCst))
}

async fn a_second_run_folds_only_the_events_since_the_first_runs_snapshot(app: Application) {
    seated(&app, 5).await;
    assert_eq!(count::<1, 0>().await, (5, 5));
    seated(&app, 2).await;

    assert_eq!(count::<1, 0>().await, (7, 2));
}

async fn a_run_below_its_threshold_writes_no_snapshot_and_after_overrides_the_setting(app: Application) {
    seated(&app, 5).await;
    assert_eq!(count::<1, 10>().await, (5, 5));

    assert_eq!(count::<1, 10>().await, (5, 5));
}

async fn a_raised_version_ignores_the_snapshots_of_the_last(app: Application) {
    seated(&app, 5).await;
    assert_eq!(count::<1, 0>().await, (5, 5));

    assert_eq!(count::<2, 0>().await, (5, 5));
    assert_eq!(count::<2, 0>().await, (5, 0));
}

async fn a_state_that_no_longer_decodes_is_ignored_and_written_again(app: Application) {
    seated(&app, 5).await;
    let context = ContextName::default();
    let undecodable = NewSnapshot {
        key: Snapshots::<Tally>::version(1).key(&context, "Count", &course()),
        command: CommandName::new("Count").unwrap(),
        version: 1,
        criteria: course(),
        head: Position::new(6),
        state: r#"{"seen":"many"}"#.to_owned(),
    };
    app.resolve::<Store>()
        .await
        .write_snapshot(&context, &undecodable)
        .await
        .unwrap();

    assert_eq!(count::<1, 0>().await, (5, 5));
    assert_eq!(count::<1, 0>().await, (5, 0));
}

async fn a_durable_command_starts_from_its_snapshot_too(app: Application) {
    seated(&app, 5).await;
    let worked = async |key: &str| {
        app.scope(async || lamport::submit(Counted, key).await.unwrap()).await;
        let worked = app.scope(async || lamport::work().await.unwrap().unwrap()).await;
        assert_eq!(worked.settled, Some(CommandStatus::Done));
        COUNTED_FOLDS.swap(0, Ordering::SeqCst)
    };

    assert_eq!(worked("first").await, 5);
    assert_eq!(worked("second").await, 0);
}

async fn a_fold_longer_than_a_page_sees_every_event_from_the_first_and_from_a_snapshot(app: Application) {
    seated(&app, 2_500).await;
    assert_eq!(count::<1, 5_000>().await, (2_500, 2_500), "below its threshold");
    assert_eq!(count::<1, 0>().await, (2_500, 2_500));
    seated(&app, 1_200).await;

    assert_eq!(count::<1, 0>().await, (3_700, 1_200));
}

/// Counts as `Count` does, at version 1. While it folds its first event it appends another
/// event of the course, if `interrupt` is set, which that clears.
struct Interrupted {
    store: Store,
    interrupt: AtomicBool,
}

impl Decider for Interrupted {
    const NAME: &'static str = "Interrupted";
    type State = Tally;
    type Rejection = Seen;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(course())
    }

    fn evolve(&self, state: Tally, _: &StoredEvent) -> lamport::Result<Tally> {
        if self.interrupt.swap(false, Ordering::SeqCst) {
            let append = Append {
                events: vec![event("Seated", &[("course", "c1")])],
                ..Append::default()
            };
            let context = ContextName::default();
            let appending = pin!(self.store.append(&context, &append));
            let appended = appending.poll(&mut Context::from_waker(Waker::noop()));
            assert!(
                matches!(appended, Poll::Ready(Ok(_))),
                "the memory store appends at once"
            );
        }
        Ok(Tally { seen: state.seen + 1 })
    }

    fn decide(&self, state: &Tally) -> Result<Events, Seen> {
        Err(Seen(state.seen))
    }

    fn snapshots() -> Option<Snapshots<Tally>> {
        Some(Snapshots::version(1))
    }
}

/// Runs `Interrupted`, and returns how many events it saw.
async fn interrupted(app: &Application, interrupt: bool) -> u32 {
    let command = Interrupted {
        store: (*app.resolve::<Store>().await).clone(),
        interrupt: AtomicBool::new(interrupt),
    };
    let error = lamport::execute(command).await.unwrap_err();
    let CommandError::Rejected(Seen(seen)) = error else {
        panic!("Interrupted refuses, not {error:?}");
    };
    seen
}

#[laravel::test(app = in_memory)]
async fn an_event_appended_while_a_run_folds_is_folded_once_by_the_next_run(app: Application) {
    seated(&app, 2_500).await;

    assert_eq!(
        interrupted(&app, true).await,
        2_500,
        "the event is past the head the run read"
    );
    assert_eq!(interrupted(&app, false).await, 2_501);
}

/// A student's registration, with their email as personal data.
#[lamport::event]
struct Registered {
    #[tag]
    course: String,
    #[tag]
    student: String,
    #[personal(subject = "student")]
    email: Personal<String>,
}

/// How many events `Emails` has folded; each test runs in a process of its own.
static EMAILS_FOLDS: AtomicU32 = AtomicU32::new(0);

/// Refuses with the emails of the course `c1`, which its snapshotted state holds.
struct Emails;

impl Decider for Emails {
    const NAME: &'static str = "Emails";
    type State = Vec<Personal<String>>;
    type Rejection = String;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(course())
    }

    fn evolve(&self, mut state: Self::State, event: &StoredEvent) -> lamport::Result<Self::State> {
        EMAILS_FOLDS.fetch_add(1, Ordering::SeqCst);
        state.extend(event.decode::<Registered>()?.map(|registered| registered.email));
        Ok(state)
    }

    fn decide(&self, state: &Self::State) -> Result<Events, String> {
        let emails = state.iter().map(|email| email.known().map_or("erased", String::as_str));
        Err(emails.collect::<Vec<_>>().join(", "))
    }

    fn snapshots() -> Option<Snapshots<Self::State>> {
        Some(Snapshots::version(1).after(1))
    }
}

async fn a_state_with_an_erased_value_is_kept_in_a_snapshot(app: Application) {
    let registered = |student: &str| {
        NewEvent::from_event(&Registered {
            course: "c1".to_owned(),
            student: student.to_owned(),
            email: format!("{student}@example.com").into(),
        })
        .unwrap()
    };
    let append = Append {
        events: vec![registered("ada"), registered("bob")],
        ..Append::default()
    };
    let store = app.resolve::<Store>().await;
    store.append(&ContextName::default(), &append).await.unwrap();
    lamport::erase(Tag::new("student", "ada").unwrap()).await.unwrap();
    let emails = async || {
        let refused = lamport::execute(Emails).await.unwrap_err();
        (refused.to_string(), EMAILS_FOLDS.swap(0, Ordering::SeqCst))
    };

    let expected = "erased, bob@example.com".to_owned();
    assert_eq!(emails().await, (expected.clone(), 2));
    assert_eq!(emails().await, (expected, 0), "the second run starts from the snapshot");
}

pub fn in_memory() -> Application {
    installed(Application::configure().for_testing(env!("CARGO_MANIFEST_DIR")))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

pub fn on_postgres() -> Application {
    installed(crate::support::configure()).create()
}

macro_rules! on_both_engines {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(
                #[laravel::test(app = super::in_memory)]
                async fn $name(app: laravel::Application) {
                    super::$name(app).await;
                }
            )*
        }

        mod slow {
            $(
                #[laravel::test(app = super::on_postgres)]
                async fn $name(app: laravel::Application) {
                    super::$name(app).await;
                }
            )*
        }
    };
}

on_both_engines!(
    a_second_run_folds_only_the_events_since_the_first_runs_snapshot,
    a_run_below_its_threshold_writes_no_snapshot_and_after_overrides_the_setting,
    a_raised_version_ignores_the_snapshots_of_the_last,
    a_state_that_no_longer_decodes_is_ignored_and_written_again,
    a_durable_command_starts_from_its_snapshot_too,
    a_state_with_an_erased_value_is_kept_in_a_snapshot,
    a_fold_longer_than_a_page_sees_every_event_from_the_first_and_from_a_snapshot,
);

mod failing {
    mod slow {
        use std::sync::atomic::Ordering;

        use lamport::CommandStatus;
        use laravel::db::{self, AssertSqlSafe};
        use laravel::testing::prelude::*;

        use super::super::{COUNTED_FOLDS, Counted, count, seated};

        /// Makes every write to the snapshots table fail, in the test's transaction.
        async fn refuse_snapshots() {
            for statement in [
                "CREATE FUNCTION refuse_snapshot() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN RAISE EXCEPTION 'no snapshots here'; END $$",
                "CREATE TRIGGER refuse BEFORE INSERT OR UPDATE ON lamport_snapshots \
                 FOR EACH ROW EXECUTE FUNCTION refuse_snapshot()",
            ] {
                db::default_connection()
                    .unwrap()
                    .query(AssertSqlSafe(statement))
                    .statement()
                    .await
                    .unwrap();
            }
        }

        #[laravel::test(app = super::super::on_postgres)]
        async fn a_snapshot_that_fails_to_write_changes_nothing_else(app: Application) {
            seated(&app, 5).await;
            refuse_snapshots().await;

            assert_eq!(count::<1, 0>().await, (5, 5));
            assert_eq!(count::<1, 0>().await, (5, 5));
            app.scope(async || lamport::submit(Counted, "first").await.unwrap())
                .await;
            let worked = app.scope(async || lamport::work().await.unwrap().unwrap()).await;
            assert_eq!(worked.settled, Some(CommandStatus::Done));
            assert_eq!(COUNTED_FOLDS.load(Ordering::SeqCst), 5);
        }
    }
}
