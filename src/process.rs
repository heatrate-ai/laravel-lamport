//! `lamport::process`: runs every registered event processor until it is caught up.

use lamport_core::Error;
use lamport_processors::{Processed, Processors, Replayed};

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
