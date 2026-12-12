//! Helpers shared by the test suites.

use lamport::{Criterion, EventName, NewEvent, Payload, Tag};

/// Returns an event named `name`, tagged with each `key`=`value` pair, with an empty payload.
pub fn event(name: &str, tags: &[(&str, &str)]) -> NewEvent {
    NewEvent {
        name: EventName::new(name).unwrap(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
        payload: Payload::from_json("{}").unwrap(),
    }
}

/// Returns a criterion selecting events with all the `key`=`value` tags.
pub fn tagged(tags: &[(&str, &str)]) -> Criterion {
    Criterion {
        names: Vec::new(),
        tags: tags
            .iter()
            .map(|(key, value)| Tag::new(*key, *value).unwrap())
            .collect(),
    }
}
