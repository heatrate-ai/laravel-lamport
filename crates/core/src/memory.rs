//! The memory engine: contexts kept in this process, for tests and development.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use crate::checkpoint::{Batch, ProcessorStatus};
use crate::criteria::Criterion;
use crate::decide::{Append, Decision, Earlier, decide};
use crate::event::{Appended, Event as _, NewEvent, Payload, StoredEvent};
use crate::inbox::{Claimed, CommandId, DeadLetter, Failure, NewCommand, Submitted, SubmittedCommand};
use crate::limits::Limits;
use crate::memory_inbox::Inbox;
use crate::names::{Actor, AppendId, ContextName, EventName, Position, ProcessorName, Tag, TagKey};
use crate::park::{Parked, Parking, Walked, check_tag};
use crate::personal::{PersonalDataErased, PersonalEntry, PersonalTag, merge};
use crate::snapshot::{FromSnapshot, NewSnapshot, SnapshotKey, StoredSnapshot};
use crate::{Metadata, Result, internal_err};

/// The events a read selected, with the head of the context when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// The position the context gives the next event appended to it. A command appends with
    /// this as its condition's marker.
    pub head: Position,
    /// The selected events, in position order.
    pub events: Vec<StoredEvent>,
}

#[derive(Debug, Default)]
struct Context {
    /// The context's events; each one's position is its index.
    events: Vec<StoredEvent>,
    /// The receipt of each identified append, by who made it and its identifier.
    receipts: HashMap<(Option<Actor>, AppendId), Appended>,
    /// Commands' snapshots, by key, with when each was written.
    snapshots: HashMap<SnapshotKey, (StoredSnapshot, SystemTime)>,
    /// The events with personal data, by index, apart; their stored payload has it merged back.
    personal: HashMap<usize, Split>,
    /// The personal tags of the events with any, by index, until their subject is erased.
    personal_tags: HashMap<usize, Vec<PersonalTag>>,
}

/// An event's or a command's payload without its personal data, and that data: each subject's,
/// until it is erased.
#[derive(Debug)]
pub(crate) struct Split {
    pub(crate) payload: Payload,
    known: Vec<PersonalEntry>,
    erased: Vec<Tag>,
}

impl Split {
    /// Returns `payload` kept apart from `personal`, which no subject's erasure has touched.
    pub(crate) fn new(payload: Payload, personal: Vec<PersonalEntry>) -> Self {
        Self {
            payload,
            known: personal,
            erased: Vec::new(),
        }
    }

    /// Returns the subjects whose data was erased.
    pub(crate) fn erased(&self) -> &[Tag] {
        &self.erased
    }

    /// Erases the data of `subject`, and returns whether there was any.
    pub(crate) fn erase(&mut self, subject: &Tag) -> bool {
        let before = self.known.len();
        self.known.retain(|entry| entry.subject != *subject);
        if self.known.len() == before {
            return false;
        }
        self.erased.push(subject.clone());
        true
    }

    /// Returns whether `entries`, an event's personal data, are this data, where an erased
    /// subject's matches whatever it holds.
    pub(crate) fn holds(&self, entries: &[PersonalEntry]) -> bool {
        self.known.len() + self.erased.len() == entries.len()
            && entries
                .iter()
                .all(|entry| self.known.contains(entry) || self.erased.contains(&entry.subject))
    }

    /// Returns the payload with the known data merged back and the erased subjects marked.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`merge`], which an accepted append's data never meets.
    pub(crate) fn merged(&self) -> Result<Payload> {
        let erased: Vec<TagKey> = self.erased.iter().map(|subject| subject.key.clone()).collect();
        merge(&self.payload, &self.known, &erased)
    }
}

impl Context {
    /// Returns the events `criteria` select, from position `from` on, at most `limit` of them.
    fn select(&self, criteria: &[Criterion], from: Position, limit: Option<usize>) -> Vec<StoredEvent> {
        let everything = Criterion::select_everything(criteria);
        // ponytail: scans every event from `from`, as the condition check does, so a read costs
        // more as the context grows (about 0.6 ms at tens of thousands of events); index events
        // by tag if a test or development store ever holds enough for that to matter.
        let start = usize::try_from(from.value()).unwrap_or(usize::MAX);
        self.events
            .iter()
            .enumerate()
            .skip(start)
            .filter(|&(index, event)| everything || self.matches(criteria, index, event))
            .take(limit.unwrap_or(usize::MAX))
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// Returns whether one of `criteria` selects `event`, the one at `index`.
    fn matches(&self, criteria: &[Criterion], index: usize, event: &StoredEvent) -> bool {
        let personal = self.personal_tags.get(&index).map_or(&[][..], Vec::as_slice);
        criteria
            .iter()
            .any(|criterion| criterion.__matches(&event.name, &event.tags, personal))
    }

    /// Appends to the context at `now`, as [`decide`] decides under `limits`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decide`].
    fn append(&mut self, append: &Append, limits: Limits, now: SystemTime) -> Result<Appended> {
        let head = self.head();
        let key = append.id.clone().map(|id| (append.metadata.actor.clone(), id));
        let earlier = key
            .as_ref()
            .and_then(|key| self.receipts.get(key))
            .map(|&appended| Earlier {
                appended,
                same_events: self.stored_the_same(appended, &append.events),
            });
        let violated = append.condition.as_ref().is_some_and(|condition| {
            self.events
                .iter()
                .enumerate()
                .skip(usize::try_from(condition.marker.value()).unwrap_or(usize::MAX))
                .any(|(index, event)| self.matches(&condition.criteria, index, event))
        });
        let decision = decide(head, earlier, violated, append, limits)?;
        if let Decision::Accept(appended) = decision {
            for (position, event) in (appended.first.value()..).zip(&append.events) {
                let payload = if event.personal.is_empty() {
                    event.payload.clone()
                } else {
                    let split = Split::new(event.payload.clone(), event.personal.clone());
                    let merged = split.merged()?;
                    self.personal.insert(self.events.len(), split);
                    merged
                };
                if !event.personal_tags.is_empty() {
                    self.personal_tags
                        .insert(self.events.len(), event.personal_tags.clone());
                }
                self.events.push(StoredEvent {
                    position: Position::new(position),
                    name: event.name.clone(),
                    tags: event.tags.clone(),
                    payload,
                    metadata: append.metadata.clone(),
                    recorded_at: now,
                });
            }
            if let Some(key) = key {
                self.receipts.insert(key, appended);
            }
        }
        Ok(decision.appended())
    }

    fn head(&self) -> Position {
        // A usize always fits in a u64 on the platforms Rust supports.
        Position::new(self.events.len() as u64)
    }

    /// Returns whether the events stored at `appended`'s positions are `events`.
    fn stored_the_same(&self, appended: Appended, events: &[NewEvent]) -> bool {
        let start = usize::try_from(appended.first.value()).unwrap_or(usize::MAX);
        let end = usize::try_from(appended.next.value()).unwrap_or(usize::MAX);
        self.events.get(start..end).is_some_and(|stored| {
            stored.len() == events.len()
                && stored.iter().zip(start..).zip(events).all(|((stored, index), event)| {
                    let same_data = match self.personal.get(&index) {
                        Some(split) => split.payload == event.payload && split.holds(&event.personal),
                        None => stored.payload == event.payload && event.personal.is_empty(),
                    };
                    stored.name == event.name && stored.tags == event.tags && same_data
                })
        })
    }
}

/// What a processor has done in a context.
#[derive(Debug, Default)]
struct Processing {
    /// The processor's checkpoint: the first event it has not gone past yet.
    position: Position,
    /// The events it has set aside, in position order.
    parked: Vec<Parked>,
    /// The tag it parked them by.
    parked_by: Option<TagKey>,
}

impl Processing {
    /// Returns where the processor is and how many events it has parked.
    fn committed(&self) -> Committed {
        let failed = self.parked.iter().filter(|row| row.error.is_some()).count();
        let count = |rows: usize| u64::try_from(rows).unwrap_or(u64::MAX);
        Committed {
            position: self.position,
            failed: count(failed),
            waiting: count(self.parked.len().saturating_sub(failed)),
        }
    }
}

/// Where a processor is and how many events it has parked, as its last batch or rewind left it.
#[derive(Debug, Default, Clone, Copy)]
struct Committed {
    position: Position,
    failed: u64,
    waiting: u64,
}

/// What a processor has done.
#[derive(Debug, Default)]
struct Slot {
    /// What it has done, held while a batch or a rewind runs.
    processing: tokio::sync::Mutex<Processing>,
    /// What its last batch or rewind left, for reads that don't wait for a batch to end.
    committed: Mutex<Committed>,
}

impl Slot {
    /// Records what a batch or a rewind left in `processing`.
    fn commit(&self, processing: &Processing) {
        *self.committed.lock().unwrap_or_else(PoisonError::into_inner) = processing.committed();
    }
}

/// What a processor has done, shared by the batches and reads of it.
type Held = Arc<Slot>;

/// Contexts kept in memory, each with its events and the receipts of its identified appends.
#[derive(Debug, Default)]
pub struct MemoryEngine {
    // ponytail: one lock for every context; a lock per context if tests ever contend on it.
    contexts: Mutex<HashMap<ContextName, Context>>,
    inboxes: Mutex<HashMap<ContextName, Inbox>>,
    /// What each processor has done, by context, held while a batch or a rewind runs.
    processing: Mutex<HashMap<(ContextName, ProcessorName), Held>>,
}

impl MemoryEngine {
    /// Applies one batch of the events `criteria` select after `processor`'s checkpoint in
    /// `context`, and advances the checkpoint unless `apply` fails.
    ///
    /// With the tag `park_by`, an event whose `apply` fails is parked instead, with the later ones
    /// that share a value of the tag, and parked events are tried again from `now` on, first, as a
    /// [`Walk`](crate::park::Walk) decides; `apply` then gets one event at a time. A batch another
    /// task is applying holds the checkpoint, and this one is [`Batch::Busy`]. Nothing is rolled
    /// back: what a failed `apply` wrote stays.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) if the processor parked events by another
    /// tag than `park_by`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the store's own arguments, and the time from the store's clock"
    )]
    pub async fn process<E: fmt::Display>(
        &self,
        context: &ContextName,
        processor: &ProcessorName,
        criteria: &[Criterion],
        limit: usize,
        park_by: Option<&TagKey>,
        now: SystemTime,
        apply: impl AsyncFnOnce(&[&StoredEvent]) -> std::result::Result<(), E> + Clone,
    ) -> Result<Batch<E>> {
        let held = self.processing(context, processor);
        let Ok(mut processing) = held.processing.try_lock() else {
            return Ok(Batch::Busy);
        };
        let parked_by = processing.parked_by.as_ref().filter(|_| !processing.parked.is_empty());
        check_tag(processor, parked_by.map(TagKey::as_str), park_by)?;
        let from = processing.position;
        let Some(key) = park_by else {
            let selection = self.read(context, criteria, from, Some(limit));
            let events: Vec<&StoredEvent> = selection.events.iter().collect();
            if let Err(error) = apply(&events).await {
                return Ok(Batch::Failed(error));
            }
            let walked = Walked::all(events.len());
            let to = walked.checkpoint(from, &selection, limit);
            processing.position = to;
            held.commit(&processing);
            return Ok(walked.batch(from, to, selection.head));
        };
        // ponytail: no transactions, so what a failed `apply` wrote stays, and parking takes one
        // event at a time, to know which one failed; a test that needs the rollback runs on
        // PostgreSQL.
        let parking = Parking::with_rows(key, processing.parked.clone(), now);
        let due = parking.due(limit);
        let retried = self.events_at(context, &due);
        let room = limit.saturating_sub(due.len());
        let selection = self.read(context, criteria, from, Some(room));
        let mut walk = parking.walk(&retried, &selection.events);
        while let Some(event) = walk.next_event() {
            walk.settle(event, apply.clone()(&[event]).await);
        }
        let walked = walk.end();
        let to = walked.checkpoint(from, &selection, room);
        processing.position = to;
        processing.parked.retain(|row| !walked.healed.contains(&row.position));
        for row in &walked.retried {
            if let Some(kept) = processing.parked.iter_mut().find(|kept| kept.position == row.position) {
                kept.clone_from(row);
            }
        }
        processing.parked.extend(walked.parked.iter().cloned());
        processing.parked_by = Some(key.clone());
        held.commit(&processing);
        Ok(walked.batch(from, to, selection.head))
    }

    /// Returns every event `processor` parked in `context`, in position order, with its event's
    /// name, once any batch it is applying has ended.
    pub async fn parked(&self, context: &ContextName, processor: &ProcessorName) -> Vec<(Parked, EventName)> {
        let held = self.processing(context, processor);
        let processing = held.processing.lock().await;
        let positions: Vec<Position> = processing.parked.iter().map(|row| row.position).collect();
        let events = self.events_at(context, &positions);
        processing
            .parked
            .iter()
            .cloned()
            .zip(events.into_iter().map(|event| event.name))
            .collect()
    }

    /// Makes every event `processor` parked in `context` because applying it failed due at `now`,
    /// and returns how many there were.
    pub async fn retry_parked(&self, context: &ContextName, processor: &ProcessorName, now: SystemTime) -> usize {
        let held = self.processing(context, processor);
        let mut processing = held.processing.lock().await;
        let mut due = 0_usize;
        for row in processing.parked.iter_mut().filter(|row| row.retry_at.is_some()) {
            row.retry_at = Some(now);
            due = due.saturating_add(1);
        }
        due
    }

    /// Returns where `processor` is in `context`, with the context's head and how many events it
    /// has parked, failed and waiting, as its last batch or rewind left them.
    #[must_use]
    pub fn status(&self, context: &ContextName, processor: &ProcessorName) -> ProcessorStatus {
        let committed = *self
            .processing(context, processor)
            .committed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let head = self
            .contexts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(context)
            .map_or(Position::ZERO, Context::head);
        ProcessorStatus {
            position: committed.position,
            head,
            failed: committed.failed,
            waiting: committed.waiting,
        }
    }

    /// Returns the events of `context` at `positions`, in position order.
    fn events_at(&self, context: &ContextName, positions: &[Position]) -> Vec<StoredEvent> {
        let contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stored) = contexts.get(context) else {
            return Vec::new();
        };
        positions
            .iter()
            .filter_map(|position| {
                let index = usize::try_from(position.value()).ok()?;
                stored.events.get(index).cloned()
            })
            .collect()
    }

    /// Empties `processor`'s read model with `reset` and sets its checkpoint in `context` back to
    /// the first event, once any batch applying has ended.
    ///
    /// If `reset` fails, the checkpoint stays; what it wrote stays too.
    ///
    /// # Errors
    ///
    /// Returns the error of `reset` if it fails.
    pub async fn rewind<E>(
        &self,
        context: &ContextName,
        processor: &ProcessorName,
        reset: impl AsyncFnOnce() -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let held = self.processing(context, processor);
        let mut processing = held.processing.lock().await;
        // ponytail: no transactions, so what a failed `reset` removed stays removed.
        reset().await?;
        processing.position = Position::ZERO;
        processing.parked.clear();
        held.commit(&processing);
        Ok(())
    }

    /// Returns what `processor` has done in `context`, starting at the first event.
    fn processing(&self, context: &ContextName, processor: &ProcessorName) -> Held {
        let mut processing = self.processing.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(processing.entry((context.clone(), processor.clone())).or_default())
    }

    /// Returns the events of `context` that `criteria` select, from position `from` on, at most
    /// `limit` of them, with the context's head.
    #[must_use]
    pub fn read(
        &self,
        context: &ContextName,
        criteria: &[Criterion],
        from: Position,
        limit: Option<usize>,
    ) -> Selection {
        let contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stored) = contexts.get(context) else {
            return Selection {
                head: Position::ZERO,
                events: Vec::new(),
            };
        };
        Selection {
            head: stored.head(),
            events: stored.select(criteria, from, limit),
        }
    }

    /// Returns the snapshot `key` of `context`, unless its head is past the context's, with the
    /// events `criteria` select from its head on, or from the first position without one, at
    /// most `limit` of them.
    #[must_use]
    pub fn read_from_snapshot(
        &self,
        context: &ContextName,
        criteria: &[Criterion],
        key: &SnapshotKey,
        limit: Option<usize>,
    ) -> FromSnapshot {
        let contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(stored) = contexts.get(context) else {
            return FromSnapshot {
                snapshot: None,
                selection: Selection {
                    head: Position::ZERO,
                    events: Vec::new(),
                },
            };
        };
        let head = stored.head();
        let snapshot = stored
            .snapshots
            .get(key)
            .map(|(snapshot, _)| snapshot)
            .filter(|snapshot| snapshot.head <= head)
            .cloned();
        let from = snapshot.as_ref().map_or(Position::ZERO, |snapshot| snapshot.head);
        FromSnapshot {
            selection: Selection {
                head,
                events: stored.select(criteria, from, limit),
            },
            snapshot,
        }
    }

    /// Removes, from every context, the snapshots last written before `before`, and returns how
    /// many.
    pub fn prune_snapshots(&self, before: SystemTime) -> u64 {
        let mut contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pruned = 0;
        for context in contexts.values_mut() {
            let kept = context.snapshots.len();
            context.snapshots.retain(|_, (_, written)| *written >= before);
            pruned += u64::try_from(kept - context.snapshots.len()).unwrap_or(u64::MAX);
        }
        pruned
    }

    /// Keeps `snapshot` in `context`, written at `now`, replacing the one under its key unless
    /// that one's head is past this one's.
    ///
    /// Nothing is kept if personal data was erased at or after the snapshot's head: its state was
    /// read before that, so it can hold the data.
    pub fn write_snapshot(&self, context: &ContextName, snapshot: &NewSnapshot, now: SystemTime) {
        let mut contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let stored = contexts.entry(context.clone()).or_default();
        let since = usize::try_from(snapshot.head.value()).unwrap_or(usize::MAX);
        let erased = |event: &StoredEvent| event.name.as_str() == PersonalDataErased::NAME;
        if stored.events.iter().skip(since).any(erased) {
            return;
        }
        let snapshots = &mut stored.snapshots;
        if snapshots
            .get(&snapshot.key)
            .is_some_and(|(kept, _)| kept.head > snapshot.head)
        {
            return;
        }
        let kept = StoredSnapshot {
            head: snapshot.head,
            state: snapshot.state.clone(),
        };
        snapshots.insert(snapshot.key, (kept, now));
    }

    /// Returns the positions the append `actor` made to `context` under `id` got, if there was one.
    #[must_use]
    pub fn receipt(&self, context: &ContextName, actor: Option<&Actor>, id: &AppendId) -> Option<Appended> {
        let contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        contexts
            .get(context)?
            .receipts
            .get(&(actor.cloned(), id.clone()))
            .copied()
    }

    /// Appends to `context` at `now`, as [`decide`] decides under `limits`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`decide`].
    pub fn append(&self, context: &ContextName, append: &Append, limits: Limits, now: SystemTime) -> Result<Appended> {
        let mut contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        contexts.entry(context.clone()).or_default().append(append, limits, now)
    }

    /// Erases the personal data of `subject` in every context at `now`, and returns how many
    /// events' and inbox commands' data.
    ///
    /// A context that held some loses its snapshots, which may hold that data too, and gets a
    /// [`PersonalDataErased`] with `metadata`, all under one lock.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) if the erasure's event is over `limits`,
    /// and [`Error::Internal`](crate::Error::Internal) if an event's payload no longer merges,
    /// which an accepted append's always does.
    pub fn erase(&self, subject: &Tag, metadata: &Metadata, limits: Limits, now: SystemTime) -> Result<u64> {
        let mut contexts = self.contexts.lock().unwrap_or_else(PoisonError::into_inner);
        let mut inboxes = self.inboxes.lock().unwrap_or_else(PoisonError::into_inner);
        let mut erased: Vec<(ContextName, u64)> = inboxes
            .iter_mut()
            .map(|(name, inbox)| (name.clone(), inbox.erase(subject)))
            .collect();
        for (name, context) in contexts.iter_mut() {
            context.personal_tags.retain(|_, tags| {
                tags.retain(|tag| tag.subject != *subject);
                !tags.is_empty()
            });
            let mut events = 0;
            for (&index, split) in &mut context.personal {
                if !split.erase(subject) {
                    continue;
                }
                let payload = split.merged()?;
                let event = context
                    .events
                    .get_mut(index)
                    .ok_or_else(|| internal_err!("the event at index {index} with personal data is missing"))?;
                event.payload = payload;
                events += 1;
            }
            match erased.iter_mut().find(|(erased, _)| erased == name) {
                Some((_, count)) => *count += events,
                None => erased.push((name.clone(), events)),
            }
        }
        erased.retain(|(_, count)| *count > 0);
        let append = Append {
            events: vec![NewEvent::from_event(&PersonalDataErased {
                subject: subject.clone(),
            })?],
            metadata: metadata.clone(),
            ..Append::default()
        };
        let mut total = 0;
        for (name, count) in erased {
            let context = contexts.entry(name).or_default();
            context.snapshots.clear();
            context.append(&append, limits, now)?;
            total += count;
        }
        Ok(total)
    }

    /// Submits `command` to the inbox of `context`, once per actor and idempotency key,
    /// available at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) if the actor submitted the key before for
    /// another command.
    pub fn submit(&self, context: &ContextName, command: &NewCommand, now: SystemTime) -> Result<Submitted> {
        self.inbox(context, |inbox| inbox.submit(command, now))
    }

    /// Claims the pending command of `context` available longest at `now` whose lease is unset
    /// or over, and holds it for `lease`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) for a lease of zero, or one too long.
    pub fn claim(&self, context: &ContextName, lease: Duration, now: SystemTime) -> Result<Option<Claimed>> {
        self.inbox(context, |inbox| inbox.claim(lease, now))
    }

    /// Marks the command `claimed` of `context` done, and returns whether the claim still held.
    #[must_use]
    pub fn mark_done(&self, context: &ContextName, claimed: &Claimed) -> bool {
        self.inbox(context, |inbox| inbox.done(claimed))
    }

    /// Returns the subjects whose personal data in the command `claimed` of `context` was erased.
    #[must_use]
    pub fn erased(&self, context: &ContextName, claimed: &Claimed) -> Vec<Tag> {
        self.inbox(context, |inbox| inbox.erased(claimed))
    }

    /// Records how a failed attempt at `claimed` of `context` leaves it, at `now`, and returns
    /// whether the claim still held.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) if a retry's delay is too long.
    pub fn fail(&self, context: &ContextName, claimed: &Claimed, failure: &Failure, now: SystemTime) -> Result<bool> {
        self.inbox(context, |inbox| inbox.fail(claimed, failure, now))
    }

    /// Returns how many commands are pending in the inbox of `context`, whether they can run now
    /// or not.
    #[must_use]
    pub fn inbox_depth(&self, context: &ContextName) -> u64 {
        self.inbox(context, |inbox| inbox.depth())
    }

    /// Returns the dead letters of `context`, the earliest failure first.
    #[must_use]
    pub fn dead_letters(&self, context: &ContextName) -> Vec<DeadLetter> {
        self.inbox(context, |inbox| inbox.dead_letters())
    }

    /// Makes the dead command `id` of `context` pending at `now` with all its attempts, and
    /// returns whether it was dead.
    #[must_use]
    pub fn retry(&self, context: &ContextName, id: CommandId, now: SystemTime) -> bool {
        self.inbox(context, |inbox| inbox.retry(id, now))
    }

    /// Returns every command submitted to `context`, in the order submitted.
    #[must_use]
    pub fn submitted(&self, context: &ContextName) -> Vec<SubmittedCommand> {
        self.inbox(context, |inbox| inbox.submitted())
    }

    fn inbox<T>(&self, context: &ContextName, act: impl FnOnce(&mut Inbox) -> T) -> T {
        let mut inboxes = self.inboxes.lock().unwrap_or_else(PoisonError::into_inner);
        act(inboxes.entry(context.clone()).or_default())
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::MemoryEngine;
    use crate::Error;
    use crate::criteria::{Condition, Criterion};
    use crate::decide::Append;
    use crate::event::{Appended, NewEvent, Payload};
    use crate::limits::Limits;
    use crate::names::{AppendId, ContextName, EventName, Position, Tag};

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;

    fn event(name: &str, course: &str) -> NewEvent {
        NewEvent {
            name: EventName::new(name).unwrap(),
            tags: vec![Tag::new("course", course).unwrap()],
            payload: Payload::from_json("{}").unwrap(),
            personal: Vec::new(),
            personal_tags: Vec::new(),
        }
    }

    fn by_course(course: &str) -> Vec<Criterion> {
        vec![Criterion {
            names: Vec::new(),
            tags: vec![Tag::new("course", course).unwrap()],
        }]
    }

    fn plain(events: Vec<NewEvent>) -> Append {
        Append {
            events,
            ..Append::default()
        }
    }

    fn positions(engine: &MemoryEngine, context: &ContextName, criteria: &[Criterion]) -> Vec<u64> {
        engine
            .read(context, criteria, Position::ZERO, None)
            .events
            .iter()
            .map(|event| event.position.value())
            .collect()
    }

    #[test]
    fn appends_get_gap_free_positions_and_move_the_head() {
        let engine = MemoryEngine::default();
        let context = ContextName::default();

        let first = engine
            .append(
                &context,
                &plain(vec![event("A", "c1"), event("A", "c2")]),
                Limits::default(),
                NOW,
            )
            .unwrap();
        let second = engine
            .append(&context, &plain(vec![event("B", "c1")]), Limits::default(), NOW)
            .unwrap();

        assert_eq!(
            first,
            Appended {
                first: Position::new(0),
                next: Position::new(2)
            }
        );
        assert_eq!(
            second,
            Appended {
                first: Position::new(2),
                next: Position::new(3)
            }
        );
        assert_eq!(engine.read(&context, &[], Position::ZERO, None).head, Position::new(3));
    }

    #[test]
    fn a_read_selects_by_criteria_from_a_position_up_to_a_limit() {
        let engine = MemoryEngine::default();
        let context = ContextName::default();
        engine
            .append(
                &context,
                &plain(vec![
                    event("A", "c1"),
                    event("A", "c2"),
                    event("B", "c1"),
                    event("C", "c1"),
                ]),
                Limits::default(),
                NOW,
            )
            .unwrap();

        assert_eq!(positions(&engine, &context, &by_course("c1")), [0, 2, 3]);
        assert_eq!(positions(&engine, &context, &[]), [0, 1, 2, 3]);
        let page = engine.read(&context, &by_course("c1"), Position::new(1), Some(1));
        assert_eq!(
            page.events
                .iter()
                .map(|event| event.position.value())
                .collect::<Vec<_>>(),
            [2]
        );
        assert_eq!(page.head, Position::new(4));
    }

    #[test]
    fn a_failed_condition_stores_nothing() {
        let engine = MemoryEngine::default();
        let context = ContextName::default();
        let read = engine.read(&context, &by_course("c1"), Position::ZERO, None);
        engine
            .append(&context, &plain(vec![event("A", "c1")]), Limits::default(), NOW)
            .unwrap();

        let guarded = Append {
            events: vec![event("B", "c1")],
            condition: Some(Condition {
                marker: read.head,
                criteria: by_course("c1"),
            }),
            ..Append::default()
        };
        assert_eq!(
            engine.append(&context, &guarded, Limits::default(), NOW),
            Err(Error::ConditionFailed)
        );
        assert_eq!(positions(&engine, &context, &[]), [0]);

        let unrelated = Append {
            condition: Some(Condition {
                marker: read.head,
                criteria: by_course("c2"),
            }),
            ..guarded
        };
        assert_eq!(
            engine
                .append(&context, &unrelated, Limits::default(), NOW)
                .unwrap()
                .first,
            Position::new(1)
        );
    }

    #[test]
    fn a_repeated_append_id_is_stored_once() {
        let engine = MemoryEngine::default();
        let context = ContextName::default();
        let once = Append {
            id: Some(AppendId::new("cmd-1").unwrap()),
            ..plain(vec![event("A", "c1")])
        };

        let first = engine.append(&context, &once, Limits::default(), NOW).unwrap();
        engine
            .append(&context, &plain(vec![event("B", "c1")]), Limits::default(), NOW)
            .unwrap();
        let again = engine.append(&context, &once, Limits::default(), NOW).unwrap();

        assert_eq!(again, first);
        assert_eq!(positions(&engine, &context, &[]), [0, 1]);
    }

    #[test]
    fn contexts_have_positions_of_their_own() {
        let engine = MemoryEngine::default();
        let other = ContextName::new("billing").unwrap();
        engine
            .append(
                &ContextName::default(),
                &plain(vec![event("A", "c1")]),
                Limits::default(),
                NOW,
            )
            .unwrap();

        assert_eq!(
            engine
                .append(&other, &plain(vec![event("A", "c1")]), Limits::default(), NOW)
                .unwrap()
                .first,
            Position::ZERO
        );
        assert_eq!(positions(&engine, &other, &[]), [0]);
    }
}
