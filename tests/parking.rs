//! A batch of a processor that parks: which events it applies, sets aside, and stops at, on both
//! stores.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::SystemTime;

use lamport::{Append, Batch, ContextName, ParkedFailure, ProcessorName, Store, TagKey};
use laravel::Application;
use laravel::time::Timestamp;

use crate::support::event;

/// How a batch went, with how many events it parked.
#[derive(Debug, PartialEq, Eq)]
struct Went {
    from: u64,
    to: u64,
    applied: usize,
    parked: usize,
    /// The parked events tried again that failed again, each with its attempts.
    retried: Vec<(u64, u32)>,
    head: u64,
    /// Why the processor stopped partway, if it did.
    stopped: Option<String>,
}

/// Applies the context's events in batches, parking by `course`, and fails at some of them.
struct Roster<'s> {
    store: &'s Store,
    name: &'static str,
    /// The positions it fails at.
    failing: Mutex<BTreeSet<u64>>,
    /// The positions it applied, in the order it applied them; on PostgreSQL, a batch that fails
    /// applies some twice.
    applied: Mutex<Vec<u64>>,
}

impl<'s> Roster<'s> {
    fn new(store: &'s Store, failing: impl IntoIterator<Item = u64>) -> Self {
        Self {
            store,
            name: "Roster",
            failing: Mutex::new(failing.into_iter().collect()),
            applied: Mutex::default(),
        }
    }

    async fn batch(&self, limit: usize) -> Went {
        let batch = self.by(Some("course"), limit).await.unwrap();
        outcome(batch)
    }

    /// Runs a batch of at most `limit` events, parking by `key`.
    async fn by(&self, key: Option<&str>, limit: usize) -> lamport::Result<Batch<String>> {
        let key = key.map(|key| TagKey::new(key).unwrap());
        self.store
            .process(
                &ContextName::default(),
                &ProcessorName::new(self.name).unwrap(),
                &[],
                limit,
                key.as_ref(),
                async |events| {
                    for event in events {
                        let position = event.position.value();
                        if self.failing.lock().unwrap().contains(&position) {
                            return Err(format!("{position} does not fit"));
                        }
                        self.applied.lock().unwrap().push(position);
                    }
                    Ok(())
                },
            )
            .await
    }

    /// Empties the read model and sets the checkpoint back to the first event.
    async fn rewind(&self) {
        self.store
            .rewind(
                &ContextName::default(),
                &ProcessorName::new(self.name).unwrap(),
                async || {
                    self.applied.lock().unwrap().clear();
                    Ok::<(), String>(())
                },
            )
            .await
            .unwrap()
            .unwrap();
    }

    /// The positions it applied, each once, in position order.
    fn applied(&self) -> Vec<u64> {
        let applied: BTreeSet<u64> = self.applied.lock().unwrap().iter().copied().collect();
        applied.into_iter().collect()
    }

    /// The positions it applied since the last call, in the order it applied them.
    fn order(&self) -> Vec<u64> {
        std::mem::take(&mut *self.applied.lock().unwrap())
    }

    /// Fails at `positions` from now on, and nowhere else.
    fn fail_at(&self, positions: impl IntoIterator<Item = u64>) {
        *self.failing.lock().unwrap() = positions.into_iter().collect();
    }
}

/// How `batch` went, for a processor that parks.
fn outcome(batch: Batch<String>) -> Went {
    match batch {
        Batch::Applied {
            from,
            to,
            applied,
            parked,
            retried,
            head,
        } => Went {
            from: from.value(),
            to: to.value(),
            applied,
            parked: parked.len(),
            retried: retried.iter().map(|row| (row.position.value(), row.attempts)).collect(),
            head: head.value(),
            stopped: None,
        },
        Batch::Stopped {
            from,
            to,
            applied,
            parked,
            retried,
            head,
            error,
        } => Went {
            from: from.value(),
            to: to.value(),
            applied,
            parked: parked.len(),
            retried: retried.iter().map(|row| (row.position.value(), row.attempts)).collect(),
            head: head.value(),
            stopped: Some(error.unwrap_or_else(|| "no tag".to_owned())),
        },
        Batch::Busy | Batch::Failed(_) => panic!("a processor that parks was {batch:?}"),
    }
}

/// Appends an event for each of `events`, its values of the tag `course`.
async fn append(store: &Store, events: &[&[&str]]) {
    let events = events
        .iter()
        .map(|courses| {
            let tags: Vec<_> = courses.iter().map(|course| ("course", *course)).collect();
            event("Enrolled", &tags)
        })
        .collect();
    store
        .append(
            &ContextName::default(),
            &Append {
                events,
                ..Append::default()
            },
        )
        .await
        .unwrap();
}

fn advanced(from: u64, to: u64, applied: usize, parked: usize, head: u64) -> Went {
    Went {
        from,
        to,
        applied,
        parked,
        retried: Vec::new(),
        head,
        stopped: None,
    }
}

async fn the_events_behind_a_failed_one_wait_batch_after_batch(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &["go"], &["rust", "zig"], &["zig"], &["go"]]).await;
    let roster = Roster::new(store, [0]);

    let first = roster.batch(10).await;
    append(store, &[&["zig"], &["go"], &["rust"]]).await;
    let second = roster.batch(10).await;

    assert_eq!(first, advanced(0, 5, 2, 3, 5));
    assert_eq!(
        second,
        advanced(5, 8, 1, 2, 8),
        "what is parked is kept between batches"
    );
    assert_eq!(roster.applied(), [1, 4, 6]);
}

async fn a_full_batch_moves_past_the_events_it_parked(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0]);

    let first = roster.batch(2).await;
    let second = roster.batch(2).await;

    assert_eq!(first, advanced(0, 2, 0, 2, 3));
    assert_eq!(second, advanced(2, 3, 1, 0, 3));
}

async fn an_event_without_the_tag_stops_the_processor_while_anything_is_parked(_app: &Application, store: &Store) {
    append(store, &[&[], &["rust"], &["go"], &[], &["go"]]).await;
    let roster = Roster::new(store, [1]);
    let stopped = |from, applied, parked| Went {
        stopped: Some("no tag".to_owned()),
        ..advanced(from, 3, applied, parked, 5)
    };

    let first = roster.batch(10).await;
    let second = roster.batch(10).await;

    assert_eq!(first, stopped(0, 2, 1), "the events before it are kept");
    assert_eq!(second, stopped(3, 0, 0));
    assert_eq!(roster.applied(), [0, 2]);
}

async fn an_event_without_the_tag_that_fails_stops_the_processor_there(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &[], &["go"]]).await;
    let roster = Roster::new(store, [1]);

    let stopped = roster.batch(10).await;
    roster.fail_at([]);
    let healed = roster.batch(10).await;

    assert_eq!(
        stopped,
        Went {
            stopped: Some("1 does not fit".to_owned()),
            ..advanced(0, 1, 1, 0, 3)
        }
    );
    assert_eq!(healed, advanced(1, 3, 2, 0, 3));
}

async fn the_hundred_and_first_failure_stops_the_processor_and_a_waiting_event_does_not_count(
    _app: &Application,
    store: &Store,
) {
    let courses: Vec<String> = (0..101).map(|index| format!("c{index}")).collect();
    let mut events: Vec<Vec<&str>> = courses.iter().map(|course| vec![course.as_str()]).collect();
    events.insert(1, vec!["c0"]);
    append(store, &events.iter().map(Vec::as_slice).collect::<Vec<_>>()).await;
    let roster = Roster::new(store, 0..102);

    let first = roster.batch(60).await;
    let second = roster.batch(60).await;
    let third = roster.batch(60).await;

    let stopped = |from, parked| Went {
        stopped: Some("101 does not fit".to_owned()),
        ..advanced(from, 101, 0, parked, 102)
    };
    assert_eq!(first, advanced(0, 60, 0, 60, 102));
    assert_eq!(second, stopped(60, 41), "a hundred failed, and one waits");
    assert_eq!(third, stopped(101, 0));
}

async fn what_one_processor_parked_holds_up_no_other(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &["rust"]]).await;
    let roster = Roster::new(store, [0]);
    let waitlist = Roster {
        name: "Waitlist",
        ..Roster::new(store, [])
    };

    let failed = roster.batch(10).await;
    let other = waitlist.batch(10).await;

    assert_eq!(failed, advanced(0, 2, 0, 2, 2));
    assert_eq!(other, advanced(0, 2, 2, 0, 2));
}

async fn a_rewind_lets_go_of_what_the_processor_parked(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;

    roster.rewind().await;
    roster.fail_at([]);
    let again = roster.batch(10).await;

    assert_eq!(again, advanced(0, 3, 3, 0, 3));
    assert_eq!(roster.applied(), [0, 1, 2]);
    assert_eq!(
        roster.batch(10).await,
        advanced(3, 3, 0, 0, 3),
        "nothing is left parked"
    );
}

async fn a_processor_that_parks_by_another_tag_fails_until_it_is_replayed(_app: &Application, store: &Store) {
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;
    append(store, &[&["java"]]).await;
    roster.fail_at([]);

    let by_student = roster.by(Some("student"), 10).await.unwrap_err();
    let by_nothing = roster.by(None, 10).await.unwrap_err();
    let unchanged = roster.batch(10).await;
    roster.rewind().await;
    let replayed = roster.by(Some("student"), 10).await.unwrap();

    assert_eq!(
        by_student.to_string(),
        "invalid input: the processor `Roster` parked events by the tag `course`; replay it to park by \
         `student`"
    );
    assert_eq!(
        by_nothing.to_string(),
        "invalid input: the processor `Roster` parked events by the tag `course`; replay it to stop parking"
    );
    assert_eq!(unchanged, advanced(3, 4, 1, 0, 4), "the failures changed nothing");
    assert!(matches!(replayed, Batch::Applied { applied: 4, .. }), "{replayed:?}");
}

async fn the_failed_events_are_listed_with_how_many_wait_for_them(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"], &["rust"], &["go"], &["go"], &["go"], &["java"]]).await;
    let roster = Roster::new(store, [0, 2]);
    roster.batch(10).await;

    let listed = store
        .parked(&ContextName::default(), &ProcessorName::new("Roster").unwrap())
        .await
        .unwrap();

    let failure = |position: u64, waiting: usize| ParkedFailure {
        position: lamport::Position::new(position),
        name: lamport::EventName::new("Enrolled").unwrap(),
        attempts: 1,
        error: format!("{position} does not fit"),
        retry_at: clock() + std::time::Duration::from_secs(10),
        waiting,
    };
    assert_eq!(listed, [failure(0, 1), failure(2, 2)]);
}

async fn retrying_makes_every_failed_event_due_at_once(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0, 2]);
    roster.batch(10).await;
    roster.order();
    let (context, processor) = (ContextName::default(), ProcessorName::new("Roster").unwrap());
    roster.fail_at([2]);

    let counted = store.count_parked(&context, &processor).await.unwrap();
    let made_due = store.retry_parked(&context, &processor).await.unwrap();
    let again = roster.batch(10).await;

    assert_eq!((counted, made_due), (3, 2));
    assert_eq!(again, went(3, 3, 2, &[(2, 2)], 3), "0 and 1 heal, and 2 fails again");
    assert_eq!(roster.applied(), [0, 1]);
    assert_eq!(store.count_parked(&context, &processor).await.unwrap(), 1);
    assert_eq!(
        store.parked(&context, &processor).await.unwrap()[0].retry_at,
        clock() + std::time::Duration::from_secs(20),
        "its attempts stay counted"
    );
}

async fn the_events_freed_by_a_heal_go_on_over_as_many_batches_as_they_take(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"], &["rust"], &["rust"], &["rust"], &["rust"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;
    roster.order();

    travel(app, 10);
    roster.fail_at([]);
    let healed = roster.batch(2).await;
    let rest = [roster.batch(2).await, roster.batch(2).await];

    assert_eq!(
        healed,
        advanced(5, 5, 2, 0, 5),
        "the heal, and the first event behind it"
    );
    assert_eq!(
        rest,
        [advanced(5, 5, 2, 0, 5), advanced(5, 5, 1, 0, 5)],
        "the rest, with nothing due any more"
    );
    assert_eq!(roster.order(), [0, 1, 2, 3, 4]);
    let (context, processor) = (ContextName::default(), ProcessorName::new("Roster").unwrap());
    assert_eq!(store.count_parked(&context, &processor).await.unwrap(), 0);
}

/// Returns where the processor `name` is: its position, the head, and its failed and waiting events.
async fn status(store: &Store, name: &str) -> (u64, u64, u64, u64) {
    let status = store
        .status(&ContextName::default(), &ProcessorName::new(name).unwrap())
        .await
        .unwrap();
    assert_eq!(status.behind(), status.head.value() - status.position.value());
    (
        status.position.value(),
        status.head.value(),
        status.failed,
        status.waiting,
    )
}

async fn a_processor_that_has_never_run_is_at_the_first_event(_: &Application, store: &Store) {
    append(store, &[&["rust"], &["go"], &["rust"]]).await;
    let roster = Roster::new(store, []);
    roster.by(None, 2).await.unwrap();

    assert_eq!(status(store, "Unrun").await, (0, 3, 0, 0));
    assert_eq!(
        status(store, "Roster").await,
        (2, 3, 0, 0),
        "past the two events it applied"
    );
}

async fn the_status_counts_the_failed_events_and_those_waiting_behind_them(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"], &["rust"], &["go"], &["rust"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;
    let parked = status(store, "Roster").await;

    travel(app, 10);
    roster.fail_at([]);
    roster.batch(10).await;

    assert_eq!(parked, (4, 4, 1, 2));
    assert_eq!(status(store, "Roster").await, (4, 4, 0, 0), "healed");
}

async fn the_status_does_not_wait_for_a_running_batch(_: &Application, store: &Store) {
    append(store, &[&["rust"], &["go"]]).await;
    let (context, processor) = (ContextName::default(), ProcessorName::new("Roster").unwrap());
    let seen = Mutex::new(None);

    store
        .process(&context, &processor, &[], 10, None, async |_| {
            *seen.lock().unwrap() = Some(store.status(&context, &processor).await.unwrap());
            Ok::<(), String>(())
        })
        .await
        .unwrap();

    let seen = seen.into_inner().unwrap().unwrap();
    assert_eq!(
        (seen.position.value(), seen.head.value()),
        (0, 2),
        "what was committed before it"
    );
    assert_eq!(status(store, "Roster").await, (2, 2, 0, 0));
}

/// Returns the time by Laravel's clock, which tests travel with, as the provider gives the memory
/// store.
fn clock() -> SystemTime {
    SystemTime::try_from(laravel::now().timestamp()).unwrap()
}

/// Travels to `seconds` after the start of the test.
fn travel(app: &Application, seconds: u64) {
    let start: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
    app.travel_to(start + std::time::Duration::from_secs(seconds));
}

fn went(from: u64, to: u64, applied: usize, retried: &[(u64, u32)], head: u64) -> Went {
    Went {
        retried: retried.to_vec(),
        ..advanced(from, to, applied, 0, head)
    }
}

async fn a_failed_event_is_tried_again_once_due_and_those_behind_it_follow_in_order(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;
    roster.order();

    travel(app, 9);
    append(store, &[&["rust"]]).await;
    let early = roster.batch(10).await;
    travel(app, 10);
    roster.fail_at([]);
    let due = roster.batch(10).await;

    assert_eq!(early, advanced(3, 4, 0, 1, 4), "not yet due, and the new event waits");
    assert_eq!(due, advanced(4, 4, 3, 0, 4));
    assert_eq!(roster.order(), [0, 1, 3], "healed, then those behind it, in order");
    assert_eq!(
        roster.batch(10).await,
        advanced(4, 4, 0, 0, 4),
        "nothing is left parked"
    );
}

async fn an_event_that_keeps_failing_waits_twice_as_long_each_time(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["rust"]]).await;
    let roster = Roster::new(store, [0]);
    roster.batch(10).await;

    let mut went_at = Vec::new();
    for seconds in [10, 29, 30, 69, 70] {
        travel(app, seconds);
        went_at.push(roster.batch(10).await);
    }

    assert_eq!(
        went_at,
        [
            went(1, 1, 0, &[(0, 2)], 1),
            went(1, 1, 0, &[], 1),
            went(1, 1, 0, &[(0, 3)], 1),
            went(1, 1, 0, &[], 1),
            went(1, 1, 0, &[(0, 4)], 1),
        ]
    );
}

async fn a_batch_tries_again_no_more_events_than_it_holds(app: &Application, store: &Store) {
    travel(app, 0);
    append(store, &[&["a"], &["b"], &["c"]]).await;
    let roster = Roster::new(store, [0, 1, 2]);
    roster.batch(10).await;
    roster.order();

    travel(app, 10);
    roster.fail_at([]);
    append(store, &[&["d"]]).await;
    let full = roster.batch(2).await;
    let rest = roster.batch(2).await;

    assert_eq!(full, advanced(3, 3, 2, 0, 4), "no room for the new event");
    assert_eq!(rest, advanced(3, 4, 2, 0, 4));
    assert_eq!(roster.order(), [0, 1, 2, 3]);
}

/// Runs each test on both stores.
macro_rules! on_both_stores {
    ($($test:ident),* $(,)?) => {
        mod memory {
            $(#[laravel::test(app = crate::support::bare)]
            async fn $test(app: laravel::Application) {
                super::$test(&app, &lamport::Store::memory().__with_clock(super::clock)).await;
            })*
        }

        mod slow {
            $(#[laravel::test(app = crate::support::create)]
            async fn $test(app: laravel::Application) {
                super::$test(&app, &crate::support::postgres()).await;
            })*
        }
    };
}

on_both_stores![
    the_events_behind_a_failed_one_wait_batch_after_batch,
    a_full_batch_moves_past_the_events_it_parked,
    an_event_without_the_tag_stops_the_processor_while_anything_is_parked,
    an_event_without_the_tag_that_fails_stops_the_processor_there,
    the_hundred_and_first_failure_stops_the_processor_and_a_waiting_event_does_not_count,
    what_one_processor_parked_holds_up_no_other,
    a_failed_event_is_tried_again_once_due_and_those_behind_it_follow_in_order,
    an_event_that_keeps_failing_waits_twice_as_long_each_time,
    a_batch_tries_again_no_more_events_than_it_holds,
    a_rewind_lets_go_of_what_the_processor_parked,
    a_processor_that_parks_by_another_tag_fails_until_it_is_replayed,
    the_failed_events_are_listed_with_how_many_wait_for_them,
    retrying_makes_every_failed_event_due_at_once,
    the_events_freed_by_a_heal_go_on_over_as_many_batches_as_they_take,
    a_processor_that_has_never_run_is_at_the_first_event,
    the_status_counts_the_failed_events_and_those_waiting_behind_them,
    the_status_does_not_wait_for_a_running_batch,
];

mod postgres {
    mod slow {
        use lamport::{Batch, ContextName, ProcessorName, TagKey};
        use laravel::db::{self, AssertSqlSafe};
        use laravel::testing::prelude::*;
        use laravel::time::Timestamp;

        use super::super::append;

        async fn run(sql: &str) -> laravel::Result<()> {
            db::default_connection()?
                .query(AssertSqlSafe(sql.to_owned()))
                .statement()
                .await?;
            Ok(())
        }

        /// A row of the parked table: position, the tag and its values, attempts, error, next try.
        type Row = (i64, String, String, i32, Option<String>, Option<Timestamp>);

        #[laravel::test(app = crate::support::create)]
        async fn a_row_keeps_its_attempts_and_next_try_and_goes_once_its_event_heals(app: Application) {
            let store = crate::support::postgres();
            super::super::travel(&app, 0);
            append(&store, &[&["a"], &["b"]]).await;
            let roster = super::super::Roster::new(&store, [0, 1]);
            roster.batch(10).await;
            let rows = async || {
                db::query!(
                    "SELECT position, tag_key, array_to_string(tag_values, ','), attempts, error, retry_at \
                     FROM lamport_parked WHERE processor = 'Roster' ORDER BY position"
                )
                .select_as::<Row>()
                .await
                .unwrap()
            };

            super::super::travel(&app, 10);
            roster.fail_at([1]);
            roster.batch(10).await;

            let next: Timestamp = "2026-12-20T09:00:30Z".parse().unwrap();
            assert_eq!(
                rows().await,
                [(
                    1,
                    "course".to_owned(),
                    "b".to_owned(),
                    2,
                    Some("1 does not fit".to_owned()),
                    Some(next)
                )],
                "the healed row is gone, and the other waits 20 seconds more"
            );
        }

        #[laravel::test(app = crate::support::create)]
        async fn a_failed_event_leaves_nothing_but_its_row_and_the_rest_commits_with_it(app: Application) {
            let now: Timestamp = "2026-12-20T09:00:00Z".parse().unwrap();
            app.travel_to(now);
            run("CREATE TABLE roster (position bigint PRIMARY KEY)").await.unwrap();
            let store = crate::support::postgres();
            append(&store, &[&["a"], &["b"], &["c"], &["d"], &["b", "e"], &["f"]]).await;

            let batch = Box::pin(store.process(
                &ContextName::default(),
                &ProcessorName::new("Roster").unwrap(),
                &[],
                10,
                Some(&TagKey::new("course").unwrap()),
                async |events| {
                    for event in events {
                        let position = event.position.value();
                        run(&format!("INSERT INTO roster VALUES ({position})")).await?;
                        match position {
                            // Fails after it wrote.
                            1 => return Err(laravel::Error::msg("no \0 room")),
                            // A statement fails, which aborts a transaction without a savepoint.
                            2 => run("INSERT INTO roster VALUES (0)").await?,
                            // Fails inside a transaction of its own.
                            3 => {
                                db::transaction(async |_| {
                                    run("INSERT INTO roster VALUES (30)").await?;
                                    Err::<(), _>(laravel::Error::msg("no seat"))
                                })
                                .await?;
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                },
            ))
            .await
            .unwrap();

            assert!(
                matches!(
                    &batch,
                    Batch::Applied { applied: 2, parked, .. } if parked.len() == 4
                ),
                "{batch:?}"
            );
            let roster = db::query!("SELECT position FROM roster ORDER BY position")
                .select_as::<i64>()
                .await
                .unwrap();
            assert_eq!(roster, [0, 5], "each failed event's writes are undone, and no other's");
            let rows = db::query!(
                "SELECT position, tag_key, array_to_string(tag_values, ','), attempts, error, retry_at \
                 FROM lamport_parked WHERE processor = 'Roster' ORDER BY position"
            )
            .select_as::<Row>()
            .await
            .unwrap();
            let due: Timestamp = "2026-12-20T09:00:10Z".parse().unwrap();
            let failed = |position, value: &str, error: &str| {
                (
                    position,
                    "course".to_owned(),
                    value.to_owned(),
                    1,
                    Some(error.to_owned()),
                    Some(due),
                )
            };
            assert_eq!(rows[0], failed(1, "b", "no \u{fffd} room"), "PostgreSQL keeps no NUL");
            assert_eq!(rows[2], failed(3, "d", "no seat"));
            assert!(rows[1].4.as_ref().unwrap().contains("duplicate key"), "{:?}", rows[1]);
            assert_eq!(rows[3], (4, "course".to_owned(), "b,e".to_owned(), 0, None, None));
        }
    }
}
