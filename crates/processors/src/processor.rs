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
    /// Returns an error if the event cannot be decoded or the read model cannot be written; the
    /// event and those after it are applied again later.
    fn apply(&self, event: &StoredEvent) -> impl Future<Output = laravel::Result<()>> + Send;

    /// Empties the read model, before it is built again from the first event.
    ///
    /// # Errors
    ///
    /// Returns an error if the read model cannot be emptied.
    fn reset(&self) -> impl Future<Output = laravel::Result<()>> + Send;
}
