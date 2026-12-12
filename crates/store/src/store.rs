//! [`Store`], the handle applications read and append through.

use std::sync::Arc;

use lamport_core::{Append, Appended, ContextName, Criterion, MemoryEngine, Position, Result, Selection};

/// The engine a store runs on. Callers never see which one it is.
#[derive(Debug, Clone)]
enum Engine {
    Memory(Arc<MemoryEngine>),
}

/// The event store: reads events by criteria and appends events under conditions.
///
/// A `Store` is a cheap handle: clones share the same events. Each context has its own gap-free
/// positions, starting at zero.
#[derive(Debug, Clone)]
pub struct Store {
    engine: Engine,
}

impl Store {
    /// Returns a store that keeps its events in this process, for tests and development.
    #[must_use]
    pub fn memory() -> Self {
        Self {
            engine: Engine::Memory(Arc::default()),
        }
    }

    /// Reads the events of `context` that `criteria` select, from position `from` on, at most
    /// `limit` of them, with the context's head.
    ///
    /// No criteria, or a criterion asking for nothing, select every event. The head is the
    /// position the next appended event gets; an append that should fail if anything it read
    /// changed uses it as its condition's marker.
    ///
    /// # Errors
    ///
    /// Returns an error if the engine fails to read.
    #[tracing::instrument(name = "lamport.read", skip_all, fields(context = %context, criteria = criteria.len(), from = %from))]
    pub async fn read(
        &self,
        context: &ContextName,
        criteria: &[Criterion],
        from: Position,
        limit: Option<usize>,
    ) -> Result<Selection> {
        match &self.engine {
            Engine::Memory(engine) => Ok(engine.read(context, criteria, from, limit)),
        }
    }

    /// Appends events to `context`, unless the append's condition fails.
    ///
    /// The events get consecutive positions from the context's head. An append with an
    /// identifier is made at most once: repeated, it is answered with the positions it got the
    /// first time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ConditionFailed`](lamport_core::Error::ConditionFailed) if an event the
    /// condition's criteria select was appended at or after its marker, and
    /// [`Error::Invalid`](lamport_core::Error::Invalid) if the marker is past the head.
    #[tracing::instrument(name = "lamport.append", skip_all, fields(context = %context, events = append.events.len()))]
    pub async fn append(&self, context: &ContextName, append: &Append) -> Result<Appended> {
        match &self.engine {
            Engine::Memory(engine) => engine.append(context, append),
        }
    }
}
