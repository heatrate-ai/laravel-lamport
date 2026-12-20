//! Which events of a batch a processor applies, sets aside, or stops at, decided the same way by
//! every engine.
//!
//! A processor may name the tag its read model is ordered by. An event it fails to apply is then
//! parked, and so is every later event that shares one of its values of that tag: they wait behind
//! it, and the others go on. An engine reads what is parked, takes its batch through a
//! [`Walk`], and stores what it is told.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::collections::HashSet;
use std::fmt;
use std::time::{Duration, SystemTime};

use crate::checkpoint::Batch;
use crate::error::{Error, Result};
use crate::event::StoredEvent;
use crate::memory::Selection;
use crate::names::{EventName, Position, ProcessorName, TagKey, TagValue};

/// The most failed events a processor may have parked. Past it, the cause is more likely an outage
/// or a broken deployment than the events, so the processor stops at the next failure.
const MAX_FAILED: usize = 100;

/// How long a failed event waits before it is tried again the first time.
const FIRST_RETRY: Duration = Duration::from_secs(10);

/// The longest a failed event waits between two attempts.
const LAST_RETRY: Duration = Duration::from_hours(1);

/// Returns how long an event that has failed `attempts` times waits before its next attempt: 10
/// seconds after the first, doubling each time, up to an hour.
#[must_use]
pub fn retry_delay(attempts: u32) -> Duration {
    let doublings = attempts.saturating_sub(1).min(16);
    FIRST_RETRY.saturating_mul(1 << doublings).min(LAST_RETRY)
}

/// Checks that `processor`, whose parked events, if it has any, were parked by the tag `parked_by`,
/// still parks by that tag.
///
/// A processor's parked events wait behind values of the tag they were parked by, so they mean
/// nothing to one that parks by another tag, or by none. Replaying the processor lets go of them.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `park_by` is another tag than `parked_by`, or none.
pub fn check_tag(processor: &ProcessorName, parked_by: Option<&str>, park_by: Option<&TagKey>) -> Result<()> {
    let Some(parked_by) = parked_by else {
        return Ok(());
    };
    let now = match park_by {
        Some(key) if key.as_str() == parked_by => return Ok(()),
        Some(key) => format!("park by `{key}`"),
        None => "stop parking".to_owned(),
    };
    Err(Error::Invalid(format!(
        "the processor `{processor}` parked events by the tag `{parked_by}`; replay it to {now}"
    )))
}

/// An event a processor has set aside: one it failed to apply, or one waiting behind such an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parked {
    /// The event's position in its context.
    pub position: Position,
    /// The event's values of the tag the processor parks by. Later events with one of them wait.
    pub values: Vec<TagValue>,
    /// How many times applying the event failed; zero for one that waits behind another.
    pub attempts: u32,
    /// Why applying the event failed the last time, or `None` for one that waits.
    pub error: Option<String>,
    /// When the event is tried again, or `None` for one that waits: it is tried once nothing
    /// parked before it shares one of its values.
    pub retry_at: Option<SystemTime>,
}

/// A parked event that failed, with how many wait behind it, as `lamport:parked` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedFailure {
    /// The event's position in its context.
    pub position: Position,
    /// The event's name.
    pub name: EventName,
    /// How many times applying the event failed.
    pub attempts: u32,
    /// Why applying the event failed the last time.
    pub error: String,
    /// When the event is tried again.
    pub retry_at: SystemTime,
    /// How many parked events wait for it: those that share one of its values, and those behind
    /// them in turn.
    pub waiting: usize,
}

/// Returns the failed events among a processor's parked `rows`, in position order, each with how
/// many of the others wait for it.
///
/// Give the rows in position order, each with its event's name.
#[must_use]
pub fn failures(rows: &[(Parked, EventName)]) -> Vec<ParkedFailure> {
    rows.iter()
        .enumerate()
        .filter_map(|(at, (row, name))| {
            let (Some(error), Some(retry_at)) = (&row.error, row.retry_at) else {
                return None;
            };
            let mut held: HashSet<&TagValue> = row.values.iter().collect();
            let mut waiting = 0_usize;
            for (later, _) in rows.iter().skip(at.saturating_add(1)) {
                if later.error.is_none() && later.values.iter().any(|value| held.contains(value)) {
                    waiting = waiting.saturating_add(1);
                    held.extend(&later.values);
                }
            }
            Some(ParkedFailure {
                position: row.position,
                name: name.clone(),
                attempts: row.attempts,
                error: error.clone(),
                retry_at,
                waiting,
            })
        })
        .collect()
}

/// What a processor has parked, as far as it decides about its next events.
#[derive(Debug, Clone)]
pub struct Parking<'k> {
    /// The tag the processor parks by.
    key: &'k TagKey,
    /// The parked events to go through before the new ones, in position order.
    rows: Vec<Parked>,
    /// Every value of the tag that a parked event has, other than those in `rows`.
    held: HashSet<TagValue>,
    /// How many of the parked events failed, rather than wait, other than those in `rows`.
    failed: usize,
    /// The time now, by the application's clock.
    now: SystemTime,
}

/// What a processor does with its next event.
enum Next {
    Apply,
    /// Set it aside, with these values of the tag.
    Wait(Vec<TagValue>),
    Stop,
}

/// A batch on its way through a processor that parks, from [`Parking::walk`].
#[derive(Debug)]
pub struct Walk<'k, 'e, E> {
    /// What is parked, with what this batch has parked so far.
    parking: Parking<'k>,
    /// The parked events still to go through.
    rows: std::vec::IntoIter<Parked>,
    /// The events of the parked ones that may be tried again, in position order.
    retried: &'e [StoredEvent],
    /// The parked event being tried again.
    trying: Option<Parked>,
    /// The new events still to come.
    events: std::slice::Iter<'e, StoredEvent>,
    walked: Walked<E>,
}

/// What became of a batch: how many events were applied, which were parked, which parked ones
/// healed or failed again, and where the processor stopped, if it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walked<E> {
    /// How many events were applied, parked ones that healed included.
    pub applied: usize,
    /// The new events set aside, in position order.
    pub parked: Vec<Parked>,
    /// The parked events that were applied this time, in position order.
    pub healed: Vec<Position>,
    /// The parked events that failed again, with their attempts, error, and next try.
    pub retried: Vec<Parked>,
    /// The event the processor stopped at, with the error if applying it failed. Without one, the
    /// event lacks the tag, and something is parked that it may depend on.
    pub stopped: Option<(Position, Option<E>)>,
}

impl<'k> Parking<'k> {
    /// Returns what a processor that parks by `key` has parked, when none of it is to be tried
    /// again: the values `held` by its parked events, and how many of those events `failed`.
    #[must_use]
    pub fn new(key: &'k TagKey, held: impl IntoIterator<Item = TagValue>, failed: usize, now: SystemTime) -> Self {
        Self {
            key,
            rows: Vec::new(),
            held: held.into_iter().collect(),
            failed,
            now,
        }
    }

    /// Returns what a processor that parks by `key` has parked: every one of its parked events,
    /// `rows`, some of which may be tried again at `now`.
    #[must_use]
    pub fn with_rows(key: &'k TagKey, mut rows: Vec<Parked>, now: SystemTime) -> Self {
        rows.sort_by_key(|row| row.position);
        Self {
            key,
            rows,
            held: HashSet::new(),
            failed: 0,
            now,
        }
    }

    /// Returns the positions of the parked events a batch of at most `limit` may try again, as if
    /// each that is tried heals: those due, and those waiting behind them. Read their events and
    /// give them to [`walk`](Self::walk).
    #[must_use]
    pub fn due(&self, limit: usize) -> Vec<Position> {
        let mut ahead = self.clone();
        let mut due = Vec::new();
        for row in &self.rows {
            if due.len() < limit && ahead.ready(row) {
                due.push(row.position);
            } else {
                ahead.keep(row);
            }
        }
        due
    }

    /// Starts a walk through the parked events, trying again those whose events are `retried`,
    /// and then through the new `events`, which come after everything parked; both in position
    /// order.
    #[must_use]
    pub fn walk<'e, E>(self, retried: &'e [StoredEvent], events: &'e [StoredEvent]) -> Walk<'k, 'e, E> {
        let mut parking = self;
        let rows = std::mem::take(&mut parking.rows).into_iter();
        Walk {
            parking,
            rows,
            retried,
            trying: None,
            events: events.iter(),
            walked: Walked::all(0),
        }
    }

    /// Returns whether the parked event `row` may be tried again: nothing parked before it shares
    /// one of its values, and it waits for nothing else or its next try is due.
    fn ready(&self, row: &Parked) -> bool {
        row.values.iter().all(|value| !self.held.contains(value))
            && row.retry_at.is_none_or(|retry_at| retry_at <= self.now)
    }

    /// Returns what the processor does with `event`, given what is parked before it.
    fn next(&self, event: &StoredEvent) -> Next {
        let values = self.values(event);
        if values.is_empty() && !self.held.is_empty() {
            Next::Stop
        } else if values.iter().any(|value| self.held.contains(value)) {
            Next::Wait(values)
        } else {
            Next::Apply
        }
    }

    /// Returns the values `event` has of the tag the processor parks by.
    fn values(&self, event: &StoredEvent) -> Vec<TagValue> {
        event
            .tags
            .iter()
            .filter(|tag| tag.key == *self.key)
            .map(|tag| tag.value.clone())
            .collect()
    }

    /// Keeps `row` parked, so that later events with one of its values wait.
    fn keep(&mut self, row: &Parked) {
        self.held.extend(row.values.iter().cloned());
        if row.error.is_some() {
            self.failed = self.failed.saturating_add(1);
        }
    }

    /// Returns when an event that has failed `attempts` times is tried again.
    fn retry_at(&self, attempts: u32) -> SystemTime {
        self.now.checked_add(retry_delay(attempts)).unwrap_or(self.now)
    }
}

impl<'e, E: fmt::Display> Walk<'_, 'e, E> {
    /// Returns the next event to apply, or `None` once the batch has ended or the processor has
    /// stopped: first the parked events that may be tried again, then the new ones. The new events
    /// it goes past are parked: each waits behind one that is.
    ///
    /// Give how applying the event went to [`settle`](Self::settle) before asking for another.
    pub fn next_event(&mut self) -> Option<&'e StoredEvent> {
        if self.walked.stopped.is_some() {
            return None;
        }
        for row in self.rows.by_ref() {
            if self.parking.ready(&row)
                && let Ok(found) = self.retried.binary_search_by_key(&row.position, |event| event.position)
                && let Some(event) = self.retried.get(found)
            {
                self.trying = Some(row);
                return Some(event);
            }
            self.parking.keep(&row);
        }
        loop {
            let event = self.events.next()?;
            match self.parking.next(event) {
                Next::Apply => return Some(event),
                Next::Wait(values) => self.park(event, values, None),
                Next::Stop => {
                    self.walked.stopped = Some((event.position, None));
                    return None;
                }
            }
        }
    }

    /// Takes in how applying `event` went. A parked event that heals is no longer parked, and one
    /// that fails again waits longer. A new event that fails is parked, unless it lacks the tag or
    /// too many failed before it, which stops the processor.
    pub fn settle(&mut self, event: &StoredEvent, applied: Result<(), E>) {
        if let Some(mut row) = self.trying.take() {
            match applied {
                Ok(()) => {
                    self.walked.applied = self.walked.applied.saturating_add(1);
                    self.walked.healed.push(row.position);
                }
                Err(error) => {
                    row.attempts = row.attempts.saturating_add(1);
                    row.error = Some(error.to_string());
                    row.retry_at = Some(self.parking.retry_at(row.attempts));
                    self.parking.keep(&row);
                    self.walked.retried.push(row);
                }
            }
            return;
        }
        let Err(error) = applied else {
            self.walked.applied = self.walked.applied.saturating_add(1);
            return;
        };
        let values = self.parking.values(event);
        if values.is_empty() || self.parking.failed >= MAX_FAILED {
            self.walked.stopped = Some((event.position, Some(error)));
        } else {
            self.parking.failed = self.parking.failed.saturating_add(1);
            self.park(event, values, Some(error.to_string()));
        }
    }

    /// Returns what became of the batch.
    #[must_use]
    pub fn end(self) -> Walked<E> {
        self.walked
    }

    /// Sets the new `event` aside, so that later events with one of its `values` wait. One that
    /// failed, with its `error`, is tried again later.
    fn park(&mut self, event: &StoredEvent, values: Vec<TagValue>, error: Option<String>) {
        self.parking.held.extend(values.iter().cloned());
        let attempts = u32::from(error.is_some());
        let retry_at = error.is_some().then(|| self.parking.retry_at(attempts));
        self.walked.parked.push(Parked {
            position: event.position,
            values,
            attempts,
            error,
            retry_at,
        });
    }
}

impl<E> Walked<E> {
    /// Returns the outcome of a batch that applied all of its `applied` events.
    #[must_use]
    pub const fn all(applied: usize) -> Self {
        Self {
            applied,
            parked: Vec::new(),
            healed: Vec::new(),
            retried: Vec::new(),
            stopped: None,
        }
    }

    /// Returns how many parked events the batch tried again.
    #[must_use]
    pub const fn tried(&self) -> usize {
        self.healed.len().saturating_add(self.retried.len())
    }

    /// Returns the checkpoint after a batch that started at `from` and read `selection`, at most
    /// `room` new events: the event it stopped at, else past the last one if the batch is full,
    /// else the head read. A batch with no room for new events leaves the checkpoint.
    #[must_use]
    pub fn checkpoint(&self, from: Position, selection: &Selection, room: usize) -> Position {
        match (&self.stopped, selection.events.last()) {
            (Some((at, _)), _) => *at,
            _ if room == 0 => from,
            (None, Some(last)) if selection.events.len() == room => {
                Position::new(last.position.value().saturating_add(1))
            }
            _ => selection.head,
        }
    }

    /// Returns how the batch went, for its caller: it moved the checkpoint from `from` to `to`, and
    /// read `head`.
    #[must_use]
    pub fn batch(self, from: Position, to: Position, head: Position) -> Batch<E> {
        let Self {
            applied,
            parked,
            retried,
            stopped,
            ..
        } = self;
        match stopped {
            None => Batch::Applied {
                from,
                to,
                applied,
                parked,
                retried,
                head,
            },
            Some((_, error)) => Batch::Stopped {
                from,
                to,
                applied,
                parked,
                retried,
                head,
                error,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::{Duration, SystemTime};

    use super::{MAX_FAILED, Parked, Parking, Walked, retry_delay};
    use crate::event::{Payload, StoredEvent};
    use crate::metadata::Metadata;
    use crate::names::{EventName, Position, Tag, TagKey, TagValue};

    /// The event at `position`, with `courses` as its values of the tag `course`.
    fn event(position: usize, courses: &[&str]) -> StoredEvent {
        let course = |value: &&str| Tag::new("course", *value).unwrap();
        StoredEvent {
            position: Position::new(position as u64),
            name: EventName::new("Enrolled").unwrap(),
            tags: std::iter::once(Tag::new("student", "ada").unwrap())
                .chain(courses.iter().map(course))
                .collect(),
            payload: Payload::from_json("{}").unwrap(),
            metadata: Metadata::default(),
            recorded_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn events(courses: &[&[&str]]) -> Vec<StoredEvent> {
        courses
            .iter()
            .enumerate()
            .map(|(position, courses)| event(position, courses))
            .collect()
    }

    fn values(values: &[&str]) -> Vec<TagValue> {
        values.iter().map(|value| TagValue::new(*value).unwrap()).collect()
    }

    /// Goes through `events` with `held` and `failed` parked before them, where applying those at
    /// `failing` fails. Returns the positions applied, and the outcome.
    fn walk(
        events: &[StoredEvent],
        held: &[&str],
        failed: usize,
        failing: &HashSet<u64>,
    ) -> (Vec<u64>, Walked<String>) {
        let key = TagKey::new("course").unwrap();
        let mut applied = Vec::new();
        let walk = Parking::new(&key, values(held), failed, at(0)).walk(&[], events);
        let walked = go(walk, failing, &mut applied);
        (applied, walked)
    }

    /// The time the tests run at.
    const NOW: SystemTime = SystemTime::UNIX_EPOCH;

    /// How far past [`NOW`] the tests run, so that a time before it fits.
    const SINCE: Duration = Duration::from_secs(1_000_000);

    fn at(seconds: i64) -> SystemTime {
        let offset = Duration::from_secs(seconds.unsigned_abs());
        if seconds < 0 {
            NOW + SINCE - offset
        } else {
            NOW + SINCE + offset
        }
    }

    /// Applies each event `walk` gives, failing those at `failing`, and notes the others in
    /// `applied`.
    fn go(mut walk: super::Walk<'_, '_, String>, failing: &HashSet<u64>, applied: &mut Vec<u64>) -> Walked<String> {
        while let Some(event) = walk.next_event() {
            let position = event.position.value();
            if failing.contains(&position) {
                walk.settle(event, Err(format!("{position} does not fit")));
            } else {
                applied.push(position);
                walk.settle(event, Ok(()));
            }
        }
        walk.end()
    }

    /// Goes through the parked `rows`, then the events from `new` on, in a batch of at most
    /// `limit`, failing those at `failing`. Returns the positions due, those applied, and the
    /// outcome.
    fn retry(
        rows: Vec<Parked>,
        events: &[StoredEvent],
        new: usize,
        limit: usize,
        failing: &[u64],
    ) -> (Vec<u64>, Vec<u64>, Walked<String>) {
        let key = TagKey::new("course").unwrap();
        let parking = Parking::with_rows(&key, rows, at(0));
        let due: Vec<u64> = parking.due(limit).iter().map(|position| position.value()).collect();
        let retried: Vec<StoredEvent> = events
            .iter()
            .filter(|event| due.contains(&event.position.value()))
            .cloned()
            .collect();
        let mut applied = Vec::new();
        let walk = parking.walk(&retried, events.get(new..).unwrap());
        let walked = go(walk, &failing.iter().copied().collect(), &mut applied);
        (due, applied, walked)
    }

    /// A failed event that has had `attempts` and is tried again at `seconds` from now.
    fn tried(position: u64, courses: &[&str], attempts: u32, seconds: i64) -> Parked {
        Parked {
            attempts,
            retry_at: Some(at(seconds)),
            ..failed(position, courses)
        }
    }

    fn failed(position: u64, courses: &[&str]) -> Parked {
        Parked {
            attempts: 1,
            error: Some(format!("{position} does not fit")),
            retry_at: Some(at(10)),
            ..waiting(position, courses)
        }
    }

    fn waiting(position: u64, courses: &[&str]) -> Parked {
        Parked {
            position: Position::new(position),
            values: values(courses),
            attempts: 0,
            error: None,
            retry_at: None,
        }
    }

    #[test]
    fn the_events_behind_a_failed_one_wait_and_the_others_are_applied() {
        let events = events(&[&["rust"], &["go"], &["rust"], &["go"]]);

        let (applied, walked) = walk(&events, &[], 0, &HashSet::from([0]));

        assert_eq!(applied, [1, 3]);
        assert_eq!(
            walked,
            Walked {
                applied: 2,
                parked: vec![failed(0, &["rust"]), waiting(2, &["rust"])],
                healed: vec![],
                retried: vec![],
                stopped: None
            }
        );
    }

    #[test]
    fn an_event_with_several_values_waits_for_any_and_then_holds_up_all_of_them() {
        let events = events(&[&["go", "rust"], &["go"], &["zig"]]);

        let (applied, walked) = walk(&events, &["rust"], 1, &HashSet::new());

        assert_eq!(applied, [2]);
        assert_eq!(walked.parked, [waiting(0, &["go", "rust"]), waiting(1, &["go"])]);
    }

    #[test]
    fn an_event_without_the_tag_is_applied_unless_something_is_parked() {
        let events = events(&[&[], &["rust"], &["go"], &[], &["go"]]);

        let (applied, walked) = walk(&events, &[], 0, &HashSet::from([1]));

        assert_eq!(applied, [0, 2]);
        assert_eq!(walked.parked, [failed(1, &["rust"])]);
        assert_eq!(walked.stopped, Some((Position::new(3), None)));
    }

    #[test]
    fn an_event_without_the_tag_that_fails_stops_the_processor() {
        let events = events(&[&["rust"], &[], &["rust"]]);

        let (applied, walked) = walk(&events, &[], 0, &HashSet::from([1]));

        assert_eq!(applied, [0]);
        assert_eq!(walked.parked, []);
        assert_eq!(
            walked.stopped,
            Some((Position::new(1), Some("1 does not fit".to_owned())))
        );
    }

    #[test]
    fn a_failure_past_the_limit_stops_the_processor_and_a_waiting_event_never_does() {
        let events = events(&[&["rust"], &["go"], &["rust"], &["zig"], &["ada"]]);

        let (applied, walked) = walk(&events, &["rust"], MAX_FAILED - 1, &HashSet::from([1, 3]));

        assert_eq!(applied, Vec::<u64>::new());
        assert_eq!(
            walked.parked,
            [waiting(0, &["rust"]), failed(1, &["go"]), waiting(2, &["rust"])]
        );
        assert_eq!(
            walked.stopped,
            Some((Position::new(3), Some("3 does not fit".to_owned())))
        );
    }

    #[test]
    fn each_failed_event_is_listed_with_the_events_that_wait_for_it_in_turn() {
        let name = || crate::names::EventName::new("Enrolled").unwrap();
        let rows = vec![
            (tried(0, &["rust"], 2, 5), name()),
            (waiting(1, &["rust", "go"]), name()),
            (waiting(2, &["go"]), name()),
            (tried(3, &["java"], 1, 9), name()),
            (waiting(4, &["java", "go"]), name()),
            (waiting(5, &["c"]), name()),
        ];

        let listed: Vec<(u64, u32, usize)> = super::failures(&rows)
            .into_iter()
            .map(|failure| (failure.position.value(), failure.attempts, failure.waiting))
            .collect();

        assert_eq!(
            listed,
            [(0, 2, 3), (3, 1, 1)],
            "1 and 2 wait for 0 through `go`, and so does 4, which waits for 3 too"
        );
    }

    #[test]
    fn a_failed_event_waits_ten_seconds_then_twice_as_long_each_time_up_to_an_hour() {
        let waits: Vec<u64> = [0, 1, 2, 3, 9, 10, 11, u32::MAX]
            .into_iter()
            .map(|attempts| retry_delay(attempts).as_secs())
            .collect();

        assert_eq!(waits, [10, 10, 20, 40, 2560, 3600, 3600, 3600]);
    }

    #[test]
    fn a_due_event_that_heals_lets_those_waiting_behind_it_go_first_in_order() {
        let events = events(&[&["rust"], &["rust"], &["go"], &["go", "rust"], &["rust"], &["java"]]);
        let rows = vec![
            tried(0, &["rust"], 1, -1),
            waiting(1, &["rust"]),
            tried(2, &["go"], 1, 5),
            waiting(3, &["go", "rust"]),
        ];

        let (due, applied, walked) = retry(rows, &events, 4, 10, &[]);

        assert_eq!(due, [0, 1], "the event not yet due holds up the one behind it");
        assert_eq!(applied, [0, 1, 5]);
        assert_eq!(
            walked,
            Walked {
                applied: 3,
                parked: vec![waiting(4, &["rust"])],
                healed: vec![Position::new(0), Position::new(1)],
                retried: vec![],
                stopped: None
            },
            "the new event waits behind the one still parked"
        );
    }

    #[test]
    fn an_event_that_fails_again_waits_twice_as_long_and_holds_up_those_behind_it() {
        let events = events(&[&["rust"], &["rust"], &["rust"]]);
        let rows = vec![tried(0, &["rust"], 2, 0), waiting(1, &["rust"])];

        let (due, applied, walked) = retry(rows, &events, 2, 10, &[0]);

        assert_eq!(due, [0, 1], "as if the event heals");
        assert_eq!(applied, [] as [u64; 0]);
        assert_eq!(walked.retried, [tried(0, &["rust"], 3, 40)]);
        assert_eq!(walked.parked, [waiting(2, &["rust"])]);
        assert_eq!(walked.healed, []);
    }

    #[test]
    fn a_waiting_event_that_fails_once_it_is_free_is_parked_as_failed() {
        let events = events(&[&["rust"], &["rust", "go"], &["go"]]);
        let rows = vec![tried(0, &["rust"], 4, 0), waiting(1, &["rust", "go"])];

        let (_, applied, walked) = retry(rows, &events, 2, 10, &[1]);

        assert_eq!(applied, [0]);
        assert_eq!(walked.retried, [tried(1, &["rust", "go"], 1, 10)]);
        assert_eq!(walked.parked, [waiting(2, &["go"])]);
    }

    #[test]
    fn a_batch_tries_again_at_most_as_many_events_as_it_holds() {
        let events = events(&[&["a"], &["b"], &["c"]]);
        let rows = vec![tried(0, &["a"], 1, 0), tried(1, &["b"], 1, 0), tried(2, &["c"], 1, 0)];

        let (due, applied, walked) = retry(rows, &events, 3, 2, &[]);

        assert_eq!(due, [0, 1]);
        assert_eq!(applied, [0, 1]);
        assert_eq!(walked.tried(), 2);
    }

    #[test]
    fn an_event_without_the_tag_goes_on_once_nothing_is_parked() {
        let events = events(&[&["rust"], &[]]);

        let (_, healed, _) = retry(vec![tried(0, &["rust"], 1, 0)], &events, 1, 10, &[]);
        let (_, failed, stopped) = retry(vec![tried(0, &["rust"], 1, 0)], &events, 1, 10, &[0]);

        assert_eq!(healed, [0, 1]);
        assert_eq!(failed, [] as [u64; 0]);
        assert_eq!(stopped.stopped, Some((Position::new(1), None)));
    }

    mod proptest {
        use std::collections::HashSet;

        use proptest::prelude::*;

        use super::super::{MAX_FAILED, Parking};
        use super::{at, event, go, walk};
        use crate::names::{TagKey, TagValue};

        // Few courses, so events often share one.
        const COURSES: [&str; 4] = ["go", "java", "rust", "zig"];

        fn courses(sizes: std::ops::RangeInclusive<usize>) -> impl Strategy<Value = Vec<&'static str>> {
            prop::sample::subsequence(COURSES.to_vec(), sizes)
        }

        proptest! {
            #[test]
            fn retrying_never_applies_an_event_before_an_earlier_one_it_shares_a_value_with(
                courses in prop::collection::vec(courses(1..=2), 1..16),
                split in any::<prop::sample::Index>(),
                first in prop::collection::hash_set(0_u64..16, 0..8),
                second in prop::collection::hash_set(0_u64..16, 0..8),
                limit in 1_usize..20,
            ) {
                let events: Vec<_> = courses.iter().enumerate().map(|(at, courses)| event(at, courses)).collect();
                let split = split.index(events.len());
                let first: Vec<u64> = first.into_iter().collect();
                let second: Vec<u64> = second.into_iter().collect();

                // The first batch parks; the second, an hour later, tries again what is due.
                let key = TagKey::new("course").unwrap();
                let mut applied = Vec::new();
                let walked = go(
                    Parking::new(&key, Vec::new(), 0, at(0)).walk(&[], events.get(..split).unwrap()),
                    &first.iter().copied().collect(),
                    &mut applied,
                );
                let parking = Parking::with_rows(&key, walked.parked.clone(), at(3600));
                let due = parking.due(limit);
                let retried: Vec<_> = events.iter().filter(|event| due.contains(&event.position)).cloned().collect();
                let again = go(parking.walk(&retried, events.get(split..).unwrap()), &second.iter().copied().collect(), &mut applied);

                prop_assert!(again.tried() <= limit);
                for (index, position) in applied.iter().enumerate() {
                    let shares = |earlier: &u64| {
                        let of = |at: u64| courses.get(usize::try_from(at).unwrap()).unwrap();
                        of(*earlier).iter().any(|course| of(*position).contains(course))
                    };
                    for earlier in (0..*position).filter(shares) {
                        prop_assert!(
                            applied.get(..index).unwrap().contains(&earlier),
                            "{position} was applied before {earlier}, in {applied:?}"
                        );
                    }
                }
            }

            #[test]
            fn no_event_is_applied_before_an_earlier_one_it_shares_a_value_with(
                batch in prop::collection::vec((prop_oneof![9 => courses(1..=3), 1 => courses(0..=0)], any::<bool>()), 0..20),
                held in courses(0..=2),
                room in 0_usize..4,
            ) {
                let events: Vec<_> = batch.iter().enumerate().map(|(at, (courses, _))| event(at, courses)).collect();
                let failing: HashSet<u64> = batch
                    .iter()
                    .zip(0..)
                    .filter_map(|((_, fails), at)| fails.then_some(at))
                    .collect();
                let already = if held.is_empty() { 0 } else { MAX_FAILED - room };

                let (applied, walked) = walk(&events, &held, already, &failing);

                // Every event before the stop was applied or parked, once, and none after it.
                let end = walked.stopped.as_ref().map_or(events.len() as u64, |(at, _)| at.value());
                let parked: Vec<u64> = walked.parked.iter().map(|parked| parked.position.value()).collect();
                let mut settled = [applied.clone(), parked.clone()].concat();
                settled.sort_unstable();
                prop_assert_eq!(settled, (0..end).collect::<Vec<_>>());
                prop_assert_eq!(walked.applied, applied.len());

                let mut blocked: HashSet<&str> = held.iter().copied().collect();
                let mut failed = already;
                for ((courses, fails), at) in batch.iter().zip(0..).take_while(|(_, at)| *at < end) {
                    let waits = courses.iter().any(|course| blocked.contains(course));
                    // Applied exactly if nothing before it that is still to come shares a value.
                    prop_assert_eq!(applied.contains(&at), !waits && !fails);
                    if let Some(row) = walked.parked.iter().find(|row| row.position.value() == at) {
                        prop_assert!(!courses.is_empty(), "an event without the tag is never parked");
                        prop_assert_eq!(row.values.iter().map(TagValue::as_str).collect::<Vec<_>>(), courses.clone());
                        prop_assert_eq!(row.error.is_some(), !waits);
                        failed += usize::from(!waits);
                        blocked.extend(courses);
                    } else {
                        prop_assert!(!courses.is_empty() || blocked.is_empty(), "it may depend on what is parked");
                    }
                }
                prop_assert!(failed <= MAX_FAILED);
                if let Some((at, error)) = &walked.stopped {
                    let (courses, _) = batch.get(usize::try_from(at.value()).unwrap()).unwrap();
                    prop_assert!(courses.is_empty() || (error.is_some() && failed == MAX_FAILED));
                }
            }
        }
    }
}
