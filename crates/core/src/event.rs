//! Events as the store keeps them: a name, tags, and a JSON payload.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::names::{EventName, Position, Tag};
use crate::{Error, Result};

/// An event type of the application, stored as JSON under its name with its tags.
///
/// The event writes its own payload with [`encode`](Event::encode) and reads it back with
/// [`decode`](Event::decode). `#[derive(Event)]` writes both; by hand, any JSON will do, as
/// below with serde.
///
/// # Examples
///
/// ```
/// use lamport::{Error, Event, Payload, Tag};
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
///
///     fn encode(&self) -> lamport::Result<Payload> {
///         Payload::from_json(serde_json::to_string(self).map_err(|_| Error::Invalid("unwritable".into()))?)
///     }
///
///     fn decode(payload: &Payload) -> lamport::Result<Self> {
///         serde_json::from_str(payload.as_json()).map_err(|_| Error::Invalid("a bad payload".into()))
///     }
/// }
/// ```
pub trait Event: Sized {
    /// The name the event is stored under. Renaming an event type keeps it if this stays.
    const NAME: &'static str;

    /// Returns the tags the event is stored with, which criteria select it by.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a tag breaks the rule for names.
    fn tags(&self) -> Result<Vec<Tag>>;

    /// Returns the event's payload: the JSON the store keeps for it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the event cannot be written as JSON. The message never
    /// quotes the event's data.
    fn encode(&self) -> Result<Payload>;

    /// Returns the event that `payload` holds, as [`encode`](Event::encode) wrote it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the payload does not fit the event. The message gives where
    /// in the payload, never what it holds.
    fn decode(payload: &Payload) -> Result<Self>;
}

/// Returns `value`, the event named `name`, as a payload, through its serde `Serialize`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if `value` does not serialize to JSON, without the error's text,
/// which may quote the event's data.
#[doc(hidden)]
pub fn encode_json<T: Serialize>(name: &str, value: &T) -> Result<Payload> {
    let json = serde_json::to_string(value).map_err(|error| {
        Error::Invalid(format!(
            "the event `{name}` does not serialize to JSON ({})",
            category(&error)
        ))
    })?;
    Ok(Payload(json.into_boxed_str()))
}

/// Returns the event named `name` that `payload` holds, through its serde `Deserialize`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the payload does not fit, naming where, without the error's
/// text, which may quote the payload.
#[doc(hidden)]
pub fn decode_json<T: DeserializeOwned>(name: &str, payload: &Payload) -> Result<T> {
    serde_json::from_str(payload.as_json()).map_err(|error| {
        Error::Invalid(format!(
            "the payload of `{name}` does not fit its type ({} error at line {}, column {})",
            category(&error),
            error.line(),
            error.column()
        ))
    })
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
    /// event's [`encode`](Event::encode) fails.
    pub fn from_event<E: Event>(event: &E) -> Result<Self> {
        Ok(Self {
            name: EventName::new(E::NAME)?,
            tags: event.tags()?,
            payload: event.encode()?,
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
    /// Returns [`Error::Invalid`] if the payload does not fit `E`, with the event's position.
    /// The message gives where in the payload, never what it holds.
    pub fn decode<E: Event>(&self) -> Result<Option<E>> {
        if self.name.as_str() != E::NAME {
            return Ok(None);
        }
        E::decode(&self.payload).map(Some).map_err(|error| match error {
            Error::Invalid(message) => Error::Invalid(format!(
                "the event at position {} does not decode: {message}",
                self.position
            )),
            other => other,
        })
    }
}

/// Names the kind of a JSON error without its text, which may quote the data.
pub(crate) fn category(error: &serde_json::Error) -> &'static str {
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
