//! How one batch of a processor's events went.

use crate::names::Position;
use crate::park::Parked;

/// How one batch of an event processor went: applied, stopped, held by another worker, or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Batch<E> {
    /// Another worker holds the processor's checkpoint, so this one applied nothing.
    Busy,
    /// The batch's events were applied or parked, and the checkpoint moved from `from` to `to` with
    /// them.
    Applied {
        /// The checkpoint before the batch: the first event not yet applied.
        from: Position,
        /// The checkpoint after it.
        to: Position,
        /// How many selected events were applied.
        applied: usize,
        /// The selected events that were parked, in position order: those that failed, and those
        /// waiting behind a parked one. Always empty for a processor that names no tag to park by.
        parked: Vec<Parked>,
        /// The parked events the batch tried again that failed again, with their attempts, error,
        /// and next try. Those that healed count as applied.
        retried: Vec<Parked>,
        /// The context's head when the batch read its events: the position the next appended
        /// event gets.
        head: Position,
    },
    /// A processor that parks stopped at an event it can neither apply nor park: the events before
    /// it were applied or parked, and the checkpoint moved to it.
    Stopped {
        /// The checkpoint before the batch.
        from: Position,
        /// The checkpoint after it: the event the processor stopped at.
        to: Position,
        /// How many selected events were applied.
        applied: usize,
        /// The selected events that were parked, in position order.
        parked: Vec<Parked>,
        /// The parked events the batch tried again that failed again.
        retried: Vec<Parked>,
        /// The context's head when the batch read its events.
        head: Position,
        /// Why applying the event failed. `None` if the processor didn't try: the event lacks the
        /// tag, so it waits until nothing is parked.
        error: Option<E>,
    },
    /// Applying an event failed, for a processor that names no tag to park by: the batch rolled
    /// back, and the checkpoint stayed.
    Failed(E),
}

/// Where an event processor is in its context, and how many events it has parked.
///
/// A processor that has never run is at the first event. The counts stay zero for a processor
/// that names no tag to park by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessorStatus {
    /// The processor's checkpoint: the first event it has not gone past yet.
    pub position: Position,
    /// The context's head: the position the next event appended takes.
    pub head: Position,
    /// How many events it parked because applying them failed.
    pub failed: u64,
    /// How many events it parked because they wait behind one that failed.
    pub waiting: u64,
}

impl ProcessorStatus {
    /// Returns how many events come after the checkpoint, whether the processor's criteria
    /// select them or not.
    #[must_use]
    pub const fn behind(&self) -> u64 {
        self.head.value().saturating_sub(self.position.value())
    }
}
