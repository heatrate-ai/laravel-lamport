//! `lamport::process`: runs every registered event processor until it is caught up; and what
//! they parked.

use lamport_core::Error;
use lamport_processors::{ParkedEvents, Processed, ProcessorState, Processors, Replayed};

use crate::execute::{Running, running};

/// Runs every registered event processor until it is caught up, and returns how each went.
///
/// Each processor applies the events its criteria select after its checkpoint, in its context
/// or the default one, in batches of 100, each in one transaction with its checkpoint, at most
/// 100 batches a call. A processor that fails, or that another worker is running, does not stop
/// the others: its [`Processed`] says so. Queue workers call it every three seconds, in the
/// tick `lamport:process`.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] outside an application's context, and [`Error::Invalid`]
/// without Lamport's config.
///
/// # Examples
///
/// ```ignore
/// for processed in lamport::process().await? {
///     tracing::info!(processor = %processed.processor, progress = ?processed.progress);
/// }
/// ```
pub async fn process() -> Result<Vec<Processed>, Error> {
    let Running { context, store, .. } = running(None).await?;
    let processors = laravel::container::resolve::<Processors>()
        .await
        .map_err(|error| Error::Internal(format!("the processor registry: {error}")))?;
    Ok(lamport_processors::process(&store, &processors, &context).await)
}

/// Runs the registered processors that read one of `contexts`, as [`process`] runs them all.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] outside an application's context, and [`Error::Invalid`]
/// without Lamport's config.
#[cfg(feature = "database-postgres")]
pub(crate) async fn process_reading(contexts: &std::collections::BTreeSet<String>) -> Result<Vec<Processed>, Error> {
    let Running { context, store, .. } = running(None).await?;
    let processors = laravel::container::resolve::<Processors>()
        .await
        .map_err(|error| Error::Internal(format!("the processor registry: {error}")))?;
    Ok(lamport_processors::process_reading(&store, &processors, &context, |reads| contexts.contains(reads)).await)
}

/// Empties the read model of the processor named `name` and builds it again from the first
/// event, and returns how it went.
///
/// The processor's `reset` and the rewind of its checkpoint commit together, after any batch a
/// queue worker is applying. If the reset fails, nothing changes ([`Replayed::NotRewound`]).
/// Otherwise the processor applies every event its criteria select, and
/// [`Replayed::Rewound`] holds how far it got: caught up, taken over by a queue worker, or
/// stopped at a failing event, with the read model holding the events before it. The console
/// command `lamport:replay {processor}` calls it.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, [`Error::Unsupported`] outside an
/// application's context, and [`Error::Storage`] if the database fails to rewind.
///
/// # Examples
///
/// ```ignore
/// if let lamport::Replayed::NotRewound { error, .. } = lamport::replay("CourseRoster").await? {
///     tracing::warn!(%error, "the roster was not reset");
/// }
/// ```
pub async fn replay(name: &str) -> Result<Replayed, Error> {
    let Running { context, store, .. } = running(None).await?;
    let processors = laravel::container::resolve::<Processors>()
        .await
        .map_err(|error| Error::Internal(format!("the processor registry: {error}")))?;
    lamport_processors::replay(&store, &processors, &context, name).await
}

/// Returns the events the processor named `processor` parked because applying them failed, or
/// those of every registered processor without one.
///
/// Each failed event comes with its position, name, attempts, last error, next try, and how many
/// events wait for it; never its payload. The console command `lamport:parked {processor?}`
/// prints them.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `processor`, [`Error::Unsupported`]
/// outside an application's context, and [`Error::Storage`] if the database fails.
///
/// # Examples
///
/// ```ignore
/// for parked in lamport::parked(None).await? {
///     tracing::warn!(processor = %parked.processor, failed = parked.failures.len());
/// }
/// ```
pub async fn parked(processor: Option<&str>) -> Result<Vec<ParkedEvents>, Error> {
    let Running { context, store, .. } = running(None).await?;
    lamport_processors::parked(&store, &*registry().await?, &context, processor).await
}

/// Returns where the processor named `processor` is, or every registered processor without one, in
/// the order they were registered.
///
/// Each comes with its context, the tag it parks by, its checkpoint, its context's head, how far
/// behind that it is, and how many events it has parked, failed and waiting. It reads what batches
/// have committed, without waiting for one that is running. The console command
/// `lamport:processors {processor?}` prints it.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `processor`, [`Error::Unsupported`]
/// outside an application's context, and [`Error::Storage`] if the database fails.
///
/// # Examples
///
/// ```ignore
/// for state in lamport::processors(None).await? {
///     tracing::info!(processor = %state.processor, behind = state.status.behind());
/// }
/// ```
pub async fn processors(processor: Option<&str>) -> Result<Vec<ProcessorState>, Error> {
    let Running { context, store, .. } = running(None).await?;
    lamport_processors::processors(&store, &*registry().await?, &context, processor).await
}

/// Makes every failed event the processor named `processor` parked due at once, by Laravel's
/// clock, and returns how many there were.
///
/// The processor's next run tries them again, first; one that fails again waits as long as its
/// attempts say. The console command `lamport:retry-parked {processor}` calls it.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `processor`, [`Error::Unsupported`]
/// outside an application's context, and [`Error::Storage`] if the database fails.
///
/// # Examples
///
/// ```ignore
/// let due = lamport::retry_parked("CourseRoster").await?;
/// ```
pub async fn retry_parked(processor: &str) -> Result<usize, Error> {
    let Running { context, store, .. } = running(None).await?;
    lamport_processors::retry_parked(&store, &*registry().await?, &context, processor).await
}

/// Measures every registered processor, which records how far behind each is and how many events
/// it has parked as gauges.
///
/// # Errors
///
/// Returns an error outside an application's context, and the first processor's error, after
/// measuring the others.
pub(crate) async fn measure() -> Result<(), Error> {
    let Running { context, store, .. } = running(None).await?;
    lamport_processors::measure(&store, &*registry().await?, &context).await
}

/// Returns the registered processors.
///
/// # Errors
///
/// Returns [`Error::Internal`] if the registry is not bound.
async fn registry() -> Result<impl std::ops::Deref<Target = Processors>, Error> {
    laravel::container::resolve::<Processors>()
        .await
        .map_err(|error| Error::Internal(format!("the processor registry: {error}")))
}
