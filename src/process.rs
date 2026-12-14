//! `lamport::process`: runs every registered event processor until it is caught up.

use lamport_core::Error;
use lamport_processors::{Processed, Processors};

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

/// Empties the read model of the processor named `name` and builds it again from the first
/// event, and returns how it went.
///
/// The processor's `reset` and the rewind of its checkpoint commit together, after any batch a
/// queue worker is applying; a failed reset changes nothing and is reported in the returned
/// [`Processed`]. The processor then applies every event its criteria select. The console
/// command `lamport:replay {processor}` calls it.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, [`Error::Unsupported`] outside an
/// application's context or on the memory store, and [`Error::Storage`] if the database fails
/// to rewind.
///
/// # Examples
///
/// ```ignore
/// let replayed = lamport::replay("CourseRoster").await?;
/// ```
pub async fn replay(name: &str) -> Result<Processed, Error> {
    let Running { context, store, .. } = running(None).await?;
    let processors = laravel::container::resolve::<Processors>()
        .await
        .map_err(|error| Error::Internal(format!("the processor registry: {error}")))?;
    lamport_processors::replay(&store, &processors, &context, name).await
}
