//! [`Store`], the handle applications read and append through.

#[cfg(feature = "database-postgres")]
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[cfg(feature = "database-postgres")]
use lamport_core::Error;
use lamport_core::{Append, Appended, ContextName, Criterion, MemoryEngine, Position, Result, Selection};

#[cfg(feature = "database-postgres")]
use crate::postgres::{self, ContextTables};

/// The engine a store runs on. Callers never see which one it is.
#[derive(Debug, Clone)]
enum Engine {
    Memory(Arc<MemoryEngine>),
    #[cfg(feature = "database-postgres")]
    Postgres(Arc<HashMap<ContextName, ContextTables>>),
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

    /// Returns a store on `PostgreSQL` that keeps each of `contexts` in its own tables.
    ///
    /// A context the store was not given is refused when it is read or appended to. The tables
    /// must exist: [`migration!`](https://docs.rs/laravel-lamport) creates them.
    ///
    /// # Examples
    ///
    /// ```
    /// use lamport::{ContextName, ContextTables, Store};
    ///
    /// let billing = ContextName::new("billing")?;
    /// let store = Store::postgres([
    ///     (ContextName::default(), ContextTables::new(&ContextName::default())?),
    ///     (billing.clone(), ContextTables::new(&billing)?),
    /// ])?;
    /// # Ok::<(), lamport::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a context is given twice, or if two tables, of one context or
    /// of two, have the same name on the same connection.
    #[cfg(feature = "database-postgres")]
    pub fn postgres(contexts: impl IntoIterator<Item = (ContextName, ContextTables)>) -> Result<Self> {
        let mut configured = HashMap::new();
        let mut claimed = HashSet::new();
        for (context, tables) in contexts {
            if configured.contains_key(&context) {
                return Err(Error::Invalid(format!("the context `{context}` is given twice")));
            }
            for table in tables.names() {
                if !claimed.insert((tables.connection.clone(), table.clone())) {
                    return Err(Error::Invalid(format!(
                        "the table `{table}` is used by two contexts, or twice by one"
                    )));
                }
            }
            configured.insert(context, tables);
        }
        Ok(Self {
            engine: Engine::Postgres(Arc::new(configured)),
        })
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
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => postgres::read(tables(contexts, context)?, criteria, from, limit).await,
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
            #[cfg(feature = "database-postgres")]
            Engine::Postgres(contexts) => postgres::append(tables(contexts, context)?, append).await,
        }
    }
}

/// Returns the tables of `context`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the store was not given the context.
#[cfg(feature = "database-postgres")]
fn tables<'a>(contexts: &'a HashMap<ContextName, ContextTables>, context: &ContextName) -> Result<&'a ContextTables> {
    contexts
        .get(context)
        .ok_or_else(|| Error::Invalid(format!("the context `{context}` is not configured")))
}
