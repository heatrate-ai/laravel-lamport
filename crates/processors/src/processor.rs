//! The `Processor` trait: what a read model selects, and how it applies and forgets events.

use lamport_core::{Criterion, Result, StoredEvent};

/// Keeps a read model up to date from the events of one context.
///
/// A processor reads the events its [`criteria`](Processor::criteria) select, in position
/// order, and [`apply`](Processor::apply)s each to its read model. Lamport keeps its position
/// in the context's checkpoints table, under its [`NAME`](Processor::NAME), and advances it in
/// the transaction that applies the events. A read model on the context's connection commits
/// with its checkpoint, so it updates exactly once; on another connection it updates at least
/// once, so applying an event twice must change nothing. To build the read model again from the
/// first event, Lamport calls [`reset`](Processor::reset) and starts over.
///
/// # Examples
///
/// ```ignore
/// use lamport::{Criterion, EventName, Processor, StoredEvent};
///
/// pub struct CourseRoster;
///
/// impl Processor for CourseRoster {
///     const NAME: &'static str = "CourseRoster";
///
///     fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
///         Ok(vec![Criterion { names: vec![EventName::new("StudentSubscribed")?], tags: vec![] }])
///     }
///
///     async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
///         if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
///             create!(Seat { course: subscribed.course, student: subscribed.student }).await?;
///         }
///         Ok(())
///     }
///
///     async fn reset(&self) -> laravel::Result<()> {
///         Seat::query().delete().await?;
///         Ok(())
///     }
/// }
/// ```
pub trait Processor: Send + Sync + 'static {
    /// The processor's name, which its checkpoint is kept under and `lamport:replay` takes.
    const NAME: &'static str;

    /// The declared context whose events the processor reads; `None` reads the default context.
    const CONTEXT: Option<&'static str> = None;

    /// The tag whose values the read model's rows depend on, such as `course`, or `None`.
    ///
    /// `None`, the default, stops the processor at an event that fails to
    /// [`apply`](Processor::apply), until it succeeds. With a tag, the event is set aside instead, or
    /// parked, and so is every later event that shares one of its values of the tag, since it may
    /// depend on the one that failed; the others go on. An event without the tag may depend on
    /// anything, so it is never parked: it stops the processor if it fails, or comes while anything
    /// is parked. So does a failure once 100 failed events are parked.
    ///
    /// A parked event that failed is tried again 10 seconds later, then after twice as long each
    /// time it fails, up to an hour, with no limit on attempts. Once it succeeds, the events waiting
    /// behind it are applied in order, before any new ones.
    ///
    /// Changing the tag, or removing it, makes a processor that has parked events fail until it is
    /// replayed, which lets go of them.
    ///
    /// Name a tag only if an event changes nothing but the rows of its own values: a read model
    /// with a total over all courses would be wrong while one of them is parked.
    const PARK_BY: Option<&'static str> = None;

    /// Returns the criteria selecting the events the read model is built from.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if a name or tag breaks the rule
    /// for names.
    fn criteria(&self) -> Result<Vec<Criterion>>;

    /// Applies one selected event to the read model, in position order.
    ///
    /// # Errors
    ///
    /// Returns an error if the event cannot be decoded or the read model cannot be written. The
    /// processor then stops there and applies the event and those after it again later, or parks it
    /// if it names a tag to [`PARK_BY`](Processor::PARK_BY).
    fn apply(&self, event: &StoredEvent) -> impl Future<Output = laravel::Result<()>> + Send;

    /// Empties the read model, before it is built again from the first event.
    ///
    /// # Errors
    ///
    /// Returns an error if the read model cannot be emptied.
    fn reset(&self) -> impl Future<Output = laravel::Result<()>> + Send;
}
