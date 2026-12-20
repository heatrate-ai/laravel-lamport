//! Where the registered processors are: their checkpoints, how far behind, and what they parked.

use lamport_core::{ContextName, Error, ProcessorName, ProcessorStatus, Result, TagKey};
use lamport_store::Store;

use crate::registry::Processors;

/// Where one registered processor is in its context, and what it has parked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessorState {
    /// The processor's name.
    pub processor: ProcessorName,
    /// The context it reads.
    pub context: ContextName,
    /// The tag it parks by, if it names one.
    pub park_by: Option<TagKey>,
    /// Its checkpoint, its context's head, and how many events it has parked.
    pub status: ProcessorStatus,
}

/// Returns where the processor named `name` is in `store`, or every registered processor without
/// one, in the order they were registered.
///
/// A processor without a context reads `default`. The store reads what batches have committed,
/// without waiting for one that is running.
///
/// # Errors
///
/// Returns [`Error::Invalid`](lamport_core::Error::Invalid) if no processor is named `name`, and
/// an error if the store fails.
pub async fn processors(
    store: &Store,
    processors: &Processors,
    default: &ContextName,
    name: Option<&str>,
) -> Result<Vec<ProcessorState>> {
    let mut found = Vec::new();
    for (registered, context, processor) in processors.entries() {
        if name.is_some_and(|name| name != registered) {
            continue;
        }
        let name = ProcessorName::new(registered)?;
        let context = context.map_or_else(|| Ok(default.clone()), ContextName::new)?;
        let park_by = processor.park_by().map(TagKey::new).transpose()?;
        let status = store.status(&context, &name).await?;
        found.push(ProcessorState {
            processor: name,
            context,
            park_by,
            status,
        });
    }
    match name {
        Some(name) if found.is_empty() => Err(Error::Invalid(format!("no processor is named `{name}`"))),
        _ => Ok(found),
    }
}
