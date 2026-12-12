//! Commands: decisions made on the events a command's criteria select.

use std::fmt;

use crate::Result;
use crate::criteria::Criterion;
use crate::event::{Event, NewEvent, StoredEvent};

/// The events a command decided to append, in order.
///
/// Events are turned into [`NewEvent`]s as they are added; an event that fails to (a tag that
/// breaks the rule for names, a payload that does not serialize) fails the command when it is
/// run, not in [`Command::decide`].
#[derive(Debug, Default)]
pub struct Events(Vec<Result<NewEvent>>);

impl Events {
    /// Returns an empty list: the command appends nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Returns a list holding `event`.
    #[must_use]
    pub fn one<E: Event>(event: &E) -> Self {
        Self::none().and(event)
    }

    /// Adds `event` after the events already in the list.
    #[must_use]
    pub fn and<E: Event>(mut self, event: &E) -> Self {
        self.0.push(NewEvent::from_event(event));
        self
    }

    /// Returns the events as the store appends them.
    ///
    /// # Errors
    ///
    /// Returns the first error of an event that could not be turned into a [`NewEvent`].
    pub fn into_new_events(self) -> Result<Vec<NewEvent>> {
        self.0.into_iter().collect()
    }
}

/// A decision against the event store, made on the events the command's criteria select.
///
/// To run a command, Lamport reads the events [`criteria`](Command::criteria) select, folds
/// them into a [`State`](Command::State) with [`evolve`](Command::evolve), asks
/// [`decide`](Command::decide), and appends the events it returns on condition that no event
/// the criteria select was appended in the meantime. There are no aggregates: the criteria are
/// the consistency boundary.
pub trait Command {
    /// The command's name, used in logs and as the name of its durable form.
    const NAME: &'static str;

    /// What the command knows of the selected events. It starts as `Default`.
    type State: Default;

    /// Why the command refused, shown to whoever asked for it.
    ///
    /// It is returned from async runs, so it must cross threads and outlive the command.
    type Rejection: fmt::Display + fmt::Debug + Send + Sync + 'static;

    /// Returns the criteria selecting the events the decision depends on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](crate::Error::Invalid) if a name or tag breaks the rule for names.
    fn criteria(&self) -> Result<Vec<Criterion>>;

    /// Returns `state` updated with one selected event, read in position order.
    ///
    /// # Errors
    ///
    /// Returns an error if the event cannot be decoded.
    fn evolve(&self, state: Self::State, event: &StoredEvent) -> Result<Self::State>;

    /// Decides what to append given the state of the selected events.
    ///
    /// # Errors
    ///
    /// Returns the command's [`Rejection`](Command::Rejection) if it refuses.
    fn decide(&self, state: &Self::State) -> std::result::Result<Events, Self::Rejection>;
}
