//! Events as the store keeps them: a name, tags, and a JSON payload.

use std::fmt;

use crate::names::{EventName, Position, Tag};
use crate::{Error, Result};

/// An event's body: one JSON value, kept as its text.
#[derive(Clone, PartialEq, Eq)]
pub struct Payload(Box<str>);

impl Payload {
    /// Returns the payload holding the JSON text `json`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `json` is not one JSON value.
    pub fn from_json(json: impl Into<String>) -> Result<Self> {
        let json = json.into();
        if serde_json::from_str::<serde::de::IgnoredAny>(&json).is_err() {
            return Err(Error::Invalid("an event payload must be one JSON value".to_owned()));
        }
        Ok(Self(json.into_boxed_str()))
    }

    /// Returns the payload's JSON text.
    #[must_use]
    pub fn as_json(&self) -> &str {
        &self.0
    }
}

/// Shows the payload's length, never its content: payloads may hold personal data.
impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Payload({} bytes)", self.0.len())
    }
}

/// An event to append: its name, its tags, and its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// The event's name.
    pub name: EventName,
    /// The event's tags, which criteria select it by.
    pub tags: Vec<Tag>,
    /// The event's body.
    pub payload: Payload,
}

/// An event read from the store, with the position it was appended at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    /// The event's position in its context.
    pub position: Position,
    /// The event's name.
    pub name: EventName,
    /// The event's tags.
    pub tags: Vec<Tag>,
    /// The event's body.
    pub payload: Payload,
}

/// The positions an append was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    /// The position of the first event appended.
    pub first: Position,
    /// The position the context gives the next event appended to it.
    pub next: Position,
}

#[cfg(test)]
mod tests {
    use super::{NewEvent, Payload};
    use crate::Error;
    use crate::names::{EventName, Tag};

    #[test]
    fn a_payload_must_be_one_json_value() {
        assert_eq!(
            Payload::from_json(r#"{"capacity":2}"#).unwrap().as_json(),
            r#"{"capacity":2}"#
        );
        let refused = Err(Error::Invalid("an event payload must be one JSON value".to_owned()));
        assert_eq!(Payload::from_json("{"), refused);
        assert_eq!(Payload::from_json("1 2"), refused);
    }

    #[test]
    fn debug_output_never_shows_the_payload() {
        let event = NewEvent {
            name: EventName::new("StudentSubscribed").unwrap(),
            tags: vec![Tag::new("student", "s1").unwrap()],
            payload: Payload::from_json(r#"{"email":"secret@example.com"}"#).unwrap(),
        };
        let shown = format!("{event:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("Payload(30 bytes)"), "{shown}");
    }
}
