//! Criteria that select events by name and tags, and the conditions appends carry.

use crate::names::{EventName, Position, Tag};
use crate::personal::PersonalTag;

/// Selects the events that carry all of `tags` and, if `names` is not empty, one of `names`.
///
/// A list of criteria selects the events that any one of them selects. A criterion with no
/// names and no tags selects every event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Criterion {
    /// Event names, any of which matches. Empty matches every name.
    pub names: Vec<EventName>,
    /// Tags, all of which the event must carry.
    pub tags: Vec<Tag>,
}

impl Criterion {
    /// Returns whether an event named `name` and tagged `tags`, without personal tags, is selected
    /// by this criterion.
    #[must_use]
    pub fn matches(&self, name: &EventName, tags: &[Tag]) -> bool {
        self.__matches(name, tags, &[])
    }

    /// Returns whether an event named `name`, tagged `tags` and `personal`, is selected by this
    /// criterion. A personal tag and an ordinary one are never equal, so each is found among its
    /// own.
    #[doc(hidden)]
    #[must_use]
    pub fn __matches(&self, name: &EventName, tags: &[Tag], personal: &[PersonalTag]) -> bool {
        (self.names.is_empty() || self.names.contains(name))
            && self
                .tags
                .iter()
                .all(|tag| tags.contains(tag) || personal.iter().any(|personal| personal.tag == *tag))
    }

    /// Returns whether `criteria` select every event: there are none, or one asks for nothing.
    #[must_use]
    pub fn select_everything(criteria: &[Self]) -> bool {
        criteria.is_empty()
            || criteria
                .iter()
                .any(|criterion| criterion.names.is_empty() && criterion.tags.is_empty())
    }
}

/// What must hold for an append to go ahead: no event that `criteria` select exists at or
/// after `marker`.
///
/// Criteria mean the same here as in a read: no criteria, or one that asks for nothing, select
/// every event, so the condition fails if anything was appended since the marker.
///
/// A command reads the events its criteria select together with the context's head, decides,
/// and appends with the head as the marker. The append then fails if another one added an
/// event the command would have read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// The first position at which a selected event fails the append.
    pub marker: Position,
    /// The criteria that select the events the condition is about.
    pub criteria: Vec<Criterion>,
}
