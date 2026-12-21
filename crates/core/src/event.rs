//! Events as the store keeps them: a name, tags, and a JSON payload.

use std::fmt;
use std::time::SystemTime;

use crate::metadata::Metadata;
use crate::names::{EventName, Position, Tag, TagKey};
use crate::personal::{PersonalEntry, PersonalField, PersonalTag, split};
use crate::{Error, Result};

/// An event type of the application, stored as JSON under its name with its tags.
///
/// The event writes its own payload with [`encode`](Event::encode) and reads it back with
/// [`decode`](Event::decode). `#[derive(Event)]` writes both, one JSON key per field; by hand,
/// any JSON will do, as below with serde.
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

    /// The fields kept apart from the event as personal data, with the tags of their subjects;
    /// none by default.
    ///
    /// [`NewEvent::from_event`] takes these fields out of the payload [`encode`](Event::encode)
    /// writes, and the store puts them back before [`decode`](Event::decode) reads it. Each
    /// field's subject must be the key of exactly one of the event's tags. `#[derive(Event)]`
    /// lists the fields marked `#[personal(subject = "...")]`.
    const PERSONAL: &'static [PersonalField] = &[];

    /// Returns the tags the event is stored with, which criteria select it by.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a tag breaks the rule for names.
    fn tags(&self) -> Result<Vec<Tag>>;

    /// Returns the event's tags whose values are personal data, each with its subject; none by
    /// default.
    ///
    /// Each is a `Tag::personal`, which the feature `personal-tags` adds, and its subject is that of
    /// one of the event's [`PERSONAL`](Event::PERSONAL) fields. `#[derive(Event)]` returns the
    /// fields marked `#[tag(personal, subject = "...")]`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a tag breaks the rule for names, without quoting its value.
    fn personal_tags(&self) -> Result<Vec<PersonalTag>> {
        Ok(Vec::new())
    }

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

/// An event's body: one JSON value, kept as its text.
///
/// A payload read back from the store also knows which subjects of the event were erased, so a
/// personal field it lacks reads as [`Personal::Erased`](crate::Personal::Erased) rather than as
/// missing.
#[derive(Clone, PartialEq, Eq)]
pub struct Payload {
    json: Box<str>,
    erased: Box<[TagKey]>,
}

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
        Ok(Self::written(json))
    }

    /// Returns the payload holding `json`, which a [`Writer`](crate::fields::Writer) wrote.
    pub(crate) fn written(json: String) -> Self {
        Self::merged(json, Vec::new())
    }

    /// Returns the payload holding `json`, whose subjects with the tag keys `erased` were erased.
    pub(crate) fn merged(json: String, erased: Vec<TagKey>) -> Self {
        Self {
            json: json.into_boxed_str(),
            erased: erased.into_boxed_slice(),
        }
    }

    /// Returns the payload's JSON text.
    #[must_use]
    pub fn as_json(&self) -> &str {
        &self.json
    }

    /// Returns the keys of the subjects whose personal data was erased, as a read from the store
    /// or a claimed command gives them; empty for a payload written here.
    #[must_use]
    pub fn erased(&self) -> &[TagKey] {
        &self.erased
    }
}

/// Shows the payload's length, never its content: payloads may hold personal data.
impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Payload({} bytes)", self.json.len())
    }
}

/// An event to append: its name, its tags, its payload, and its personal data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// The event's name.
    pub name: EventName,
    /// The event's tags, which criteria select it by.
    pub tags: Vec<Tag>,
    /// The event's body, without its personal data.
    pub payload: Payload,
    /// The event's personal fields, one entry per subject, kept apart from the event.
    pub personal: Vec<PersonalEntry>,
    /// The event's tags whose values are personal data, kept apart from the event and its other
    /// tags. Each one's subject has an entry in [`personal`](Self::personal).
    pub personal_tags: Vec<PersonalTag>,
}

impl NewEvent {
    /// Returns `event` as the store keeps it: its name, its tags, its JSON payload, its
    /// [personal fields](Event::PERSONAL) taken out of the payload, and its
    /// [personal tags](Event::personal_tags).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the name or a tag breaks the rule for names, if the event's
    /// [`encode`](Event::encode) fails, or if a personal field's subject is not exactly one of
    /// its tags.
    pub fn from_event<E: Event>(event: &E) -> Result<Self> {
        let name = EventName::new(E::NAME)?;
        let tags = event.tags()?;
        let payload = event.encode()?;
        let (payload, personal) = if E::PERSONAL.is_empty() {
            (payload, Vec::new())
        } else {
            split(E::NAME, &payload, E::PERSONAL, &tags)?
        };
        Ok(Self {
            name,
            tags,
            payload,
            personal,
            personal_tags: event.personal_tags()?,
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
    /// Who caused the event, the request it came from, and what led to it.
    pub metadata: Metadata,
    /// When the event was appended, by Laravel's clock. `PostgreSQL` keeps it to the microsecond.
    ///
    /// Events appended together share it. Order events by [`position`](Self::position) instead:
    /// clocks of two servers can disagree, and a clock can be set back.
    pub recorded_at: SystemTime,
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
