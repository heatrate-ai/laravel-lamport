//! Commands: decisions made on the events a command's criteria select.

use std::fmt;

use crate::Result;
use crate::criteria::Criterion;
use crate::event::{Event, NewEvent, StoredEvent};
use crate::snapshot::Snapshots;

/// The events a command decided to append, in order.
///
/// Events are turned into [`NewEvent`]s as they are added; an event that fails to (a tag that
/// breaks the rule for names, a payload that does not serialize) fails the command when it is
/// run, not in [`Decider::decide`].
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

/// A command's decision against the event store, made on the events its criteria select.
///
/// A command decides for itself, so a command type implements `Decider`: an initial state,
/// [`evolve`](Decider::evolve) to fold events into it, and [`decide`](Decider::decide). That is
/// all [`lamport::execute`] needs; a command that can also wait in the inbox implements
/// [`Command`](crate::Command) too, usually through `#[lamport::command]`.
///
/// [`lamport::execute`]: https://docs.rs/laravel-lamport/latest/lamport/fn.execute.html
///
/// To run a command, Lamport reads the events [`criteria`](Decider::criteria) select, folds
/// them into a [`State`](Decider::State) with [`evolve`](Decider::evolve), asks
/// [`decide`](Decider::decide), and appends the events it returns on condition that no event
/// the criteria select was appended in the meantime. There are no aggregates: the criteria are
/// the consistency boundary.
pub trait Decider {
    /// The command's name, used in logs, on the events it appends, and as the name of its durable
    /// form.
    ///
    /// It follows the rule for names: not empty, at most 255 bytes, no control characters.
    const NAME: &'static str;

    /// What the command knows of the selected events. It starts as `Default`.
    ///
    /// A run holds it while it reads the next page of events, so it must cross threads.
    type State: Default + Send;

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
    /// Returns the command's [`Rejection`](Decider::Rejection) if it refuses.
    fn decide(&self, state: &Self::State) -> std::result::Result<Events, Self::Rejection>;

    /// Returns how the command's state is kept in snapshots, or `None`, the default, to fold
    /// every selected event on each run.
    ///
    /// Opt in for a state that takes hundreds of events or more to rebuild; for fewer, reading
    /// the snapshot costs about what it saves. Commands with the same criteria share a snapshot,
    /// so [`evolve`](Decider::evolve) must then depend only on the events. To learn more, read
    /// [`Snapshots`].
    #[must_use]
    fn snapshots() -> Option<Snapshots<Self::State>> {
        None
    }
}
