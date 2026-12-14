//! How one batch of a processor's events went.

use crate::names::Position;

/// How one batch of an event processor went: applied, held by another worker, or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Batch<E> {
    /// Another worker holds the processor's checkpoint, so this one applied nothing.
    Busy,
    /// The batch's events were applied, and the checkpoint moved from `from` to `to` with them.
    Applied {
        /// The checkpoint before the batch: the first event not yet applied.
        from: Position,
        /// The checkpoint after it.
        to: Position,
        /// How many selected events were applied.
        applied: usize,
        /// The context's head when the batch read its events: the position the next appended
        /// event gets.
        head: Position,
    },
    /// Applying an event failed: the batch rolled back, and the checkpoint stayed.
    Failed(E),
}
