//! Events as the store keeps them: a name, tags, and a JSON payload.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::names::{EventName, Position, Tag};
use crate::{Error, Result};

/// An event type of the application, stored as JSON under its name with its tags.
///
/// # Examples
///
/// ```
/// use lamport::{Event, Tag};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// struct StudentSubscribed {
///     course: String,
///     student: String,
/// }
///
/// impl Event for StudentSubscribed {
///     const NAME: &'static str = "StudentSubscribed";
///
///     fn tags(&self) -> lamport::Result<Vec<Tag>> {
///         Ok(vec![Tag::new("course", &self.course)?, Tag::new("student", &self.student)?])
///     }
/// }
/// ```
pub trait Event: Serialize + DeserializeOwned {
    /// The name the event is stored under. Renaming an event type keeps it if this stays.
    const NAME: &'static str;

    /// Returns the tags the event is stored with, which criteria select it by.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a tag breaks the rule for names.
    fn tags(&self) -> Result<Vec<Tag>>;
}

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

impl NewEvent {
    /// Returns `event` as the store keeps it: its name, its tags, and its JSON payload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the name or a tag breaks the rule for names, or if the
    /// event does not serialize to JSON.
    pub fn from_event<E: Event>(event: &E) -> Result<Self> {
        let name = EventName::new(E::NAME)?;
        let tags = event.tags()?;
        // The error's text is left out: it may quote the event's data.
        let json = serde_json::to_string(event).map_err(|error| {
            Error::Invalid(format!(
                "the event `{name}` does not serialize to JSON ({})",
                category(&error)
            ))
        })?;
        Ok(Self {
            name,
            tags,
            payload: Payload(json.into_boxed_str()),
        })
    }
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

impl StoredEvent {
    /// Returns the event as an `E` if it is stored under `E::NAME`, and `None` if it is another
    /// event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the payload does not fit `E`. The message gives where in
    /// the payload, never what it holds.
    pub fn decode<E: Event>(&self) -> Result<Option<E>> {
        if self.name.as_str() != E::NAME {
            return Ok(None);
        }
        // The error's text is left out: it may quote the payload.
        serde_json::from_str(self.payload.as_json()).map(Some).map_err(|error| {
            Error::Invalid(format!(
                "the payload of `{}` at position {} does not fit its type ({} error at line {}, column {})",
                self.name,
                self.position,
                category(&error),
                error.line(),
                error.column()
            ))
        })
    }
}

/// Names the kind of a JSON error without its text, which may quote the data.
fn category(error: &serde_json::Error) -> &'static str {
    match error.classify() {
        serde_json::error::Category::Io => "I/O",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "end of input",
    }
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
