//! A batch of a processor that parks: which events it applies, sets aside, and stops at, on both
//! stores.

use std::collections::BTreeSet;
use std::sync::Mutex;

use lamport::{Append, Batch, ContextName, ProcessorName, Store, TagKey};

use crate::support::event;

/// How a batch went, with how many events it parked.
#[derive(Debug, PartialEq, Eq)]
struct Went {
    from: u64,
    to: u64,
    applied: usize,
    parked: usize,
    head: u64,
    /// Why the processor stopped partway, if it did.
    stopped: Option<String>,
}

/// Applies the context's events in batches, parking by `course`, and fails at some of them.
struct Roster<'s> {
    store: &'s Store,
    name: &'static str,
    /// The positions it fails at.
    failing: BTreeSet<u64>,
    /// The positions it applied.
    applied: Mutex<BTreeSet<u64>>,
}

impl<'s> Roster<'s> {
    fn new(store: &'s Store, failing: impl IntoIterator<Item = u64>) -> Self {
        Self {
            store,
            name: "Roster",
            failing: failing.into_iter().collect(),
            applied: Mutex::default(),
        }
    }

    async fn batch(&self, limit: usize) -> Went {
        let batch = self
            .store
            .process(
                &ContextName::default(),
                &ProcessorName::new(self.name).unwrap(),
                &[],
                limit,
                Some(&TagKey::new("course").unwrap()),
                async |events| {
                    for event in events {
                        let position = event.position.value();
                        if self.failing.contains(&position) {
                            return Err(format!("{position} does not fit"));
                        }
                        self.applied.lock().unwrap().insert(position);
                    }
                    Ok(())
                },
            )
            .await
            .unwrap();
        match batch {
            Batch::Applied {
                from,
                to,
                applied,
                parked,
                head,
            } => Went {
                from: from.value(),
                to: to.value(),
                applied,
                parked: parked.len(),
                head: head.value(),
                stopped: None,
            },
            Batch::Stopped {
                from,
                to,
                applied,
                parked,
                head,
                error,
            } => Went {
                from: from.value(),
                to: to.value(),
                applied,
                parked: parked.len(),
                head: head.value(),
                stopped: Some(error.unwrap_or_else(|| "no tag".to_owned())),
            },
            Batch::Busy | Batch::Failed(_) => panic!("a processor that parks was {batch:?}"),
        }
    }

    fn applied(&self) -> Vec<u64> {
        self.applied.lock().unwrap().iter().copied().collect()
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
        head,
        stopped: None,
    }
}

async fn the_events_behind_a_failed_one_wait_batch_after_batch(store: &Store) {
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

async fn a_full_batch_moves_past_the_events_it_parked(store: &Store) {
    append(store, &[&["rust"], &["rust"], &["go"]]).await;
    let roster = Roster::new(store, [0]);

    let first = roster.batch(2).await;
    let second = roster.batch(2).await;

    assert_eq!(first, advanced(0, 2, 0, 2, 3));
    assert_eq!(second, advanced(2, 3, 1, 0, 3));
}

async fn an_event_without_the_tag_stops_the_processor_while_anything_is_parked(store: &Store) {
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

async fn an_event_without_the_tag_that_fails_stops_the_processor_there(store: &Store) {
    append(store, &[&["rust"], &[], &["go"]]).await;
    let mut roster = Roster::new(store, [1]);

    let stopped = roster.batch(10).await;
    roster.failing.clear();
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

async fn the_hundred_and_first_failure_stops_the_processor_and_a_waiting_event_does_not_count(store: &Store) {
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

async fn what_one_processor_parked_holds_up_no_other(store: &Store) {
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

/// Runs each test on both stores.
macro_rules! on_both_stores {
    ($($test:ident),* $(,)?) => {
        mod memory {
            $(#[tokio::test]
            async fn $test() {
                super::$test(&lamport::Store::memory()).await;
            })*
        }

        mod slow {
            $(#[laravel::test(app = crate::support::create)]
            async fn $test() {
                super::$test(&crate::support::postgres()).await;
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
