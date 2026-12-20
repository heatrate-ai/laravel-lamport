//! What the registered processors parked: listing it and retrying it; and measuring every
//! processor.

use lamport_core::{ContextName, Error, ParkedFailure, ProcessorName, Result};
use lamport_store::Store;

use crate::registry::Processors;

/// The events one registered processor parked because applying them failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedEvents {
    /// The processor's name.
    pub processor: ProcessorName,
    /// Its failed events, in position order, each with how many events wait for it.
    pub failures: Vec<ParkedFailure>,
}

/// Returns the failed events of the processor named `name` in `store`, or of every registered
/// processor without one, in the order they were registered.
///
/// A processor without a context reads `default`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, and an error if the store fails.
pub async fn parked(
    store: &Store,
    processors: &Processors,
    default: &ContextName,
    name: Option<&str>,
) -> Result<Vec<ParkedEvents>> {
    let mut parked = Vec::new();
    for (registered, context, _) in processors.entries() {
        if name.is_some_and(|name| name != registered) {
            continue;
        }
        let processor = ProcessorName::new(registered)?;
        let failures = store.parked(&context_of(context, default)?, &processor).await?;
        parked.push(ParkedEvents { processor, failures });
    }
    match name {
        Some(name) if parked.is_empty() => Err(unknown(name)),
        _ => Ok(parked),
    }
}

/// Makes every failed event the processor named `name` parked in `store` due at once, and returns
/// how many there were.
///
/// A processor without a context reads `default`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if no processor is named `name`, and an error if the store fails.
pub async fn retry_parked(store: &Store, processors: &Processors, default: &ContextName, name: &str) -> Result<usize> {
    let Some((context, _)) = processors.find(name) else {
        return Err(unknown(name));
    };
    store
        .retry_parked(&context_of(context, default)?, &ProcessorName::new(name)?)
        .await
}

/// Measures every registered processor in `store`, which records how far behind each is and how
/// many events it has parked as gauges.
///
/// A processor whose measure fails is logged, and the others are measured.
///
/// # Errors
///
/// Returns the first processor's error, after measuring the others.
pub async fn measure(store: &Store, processors: &Processors, default: &ContextName) -> Result<()> {
    let mut failed = None;
    for (name, context, _) in processors.entries() {
        let measured = async {
            store
                .measure(&context_of(context, default)?, &ProcessorName::new(name)?)
                .await
        };
        if let Err(error) = measured.await {
            tracing::error!(processor = name, error = %error, "measuring a processor failed");
            failed.get_or_insert(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// Returns the context a processor reads: its own, or `default`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `context` breaks the rule for context names.
fn context_of(context: Option<&str>, default: &ContextName) -> Result<ContextName> {
    context.map_or_else(|| Ok(default.clone()), ContextName::new)
}

/// Returns the error for a processor name that none is registered under.
fn unknown(name: &str) -> Error {
    Error::Invalid(format!("no processor is named `{name}`"))
}
