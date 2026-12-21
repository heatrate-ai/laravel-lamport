//! Personal data: the fields of an event kept apart from it, so erasing a person deletes them.

use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;

use crate::event::{Event, NewEvent, Payload, category};
use crate::fields::Writer;
use crate::names::{Tag, TagKey};
use crate::{Error, Result, internal_err};

/// A field of personal data: its value, or `Erased` once its subject was erased.
///
/// Mark the field `#[personal(subject = "...")]` on an event, naming the tag of the person the
/// value belongs to. Lamport keeps the value apart from the event, and erasing that person
/// deletes it, while the event stays. Every `evolve`, `decide`, and processor that reads the
/// field says what it does once the value is gone.
///
/// `Debug` never shows the value, and an `Erased` value can't be stored: appending an event
/// with one fails. Only a [snapshot](crate::Snapshots) of a state keeps one, as erased.
///
/// # Examples
///
/// ```
/// use lamport::Personal;
///
/// let email: Personal<String> = "ada@example.com".to_owned().into();
/// assert_eq!(email.known().map(String::as_str), Some("ada@example.com"));
///
/// let erased: Personal<String> = Personal::Erased;
/// assert_eq!(erased.known(), None);
/// assert_eq!(format!("{erased:?}"), "Erased");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Personal<T> {
    /// The value, as it was appended.
    Known(T),
    /// The value was deleted when its subject was erased.
    Erased,
}

impl<T> Personal<T> {
    /// Returns the value, or `None` if it was erased.
    #[must_use]
    pub fn known(&self) -> Option<&T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Erased => None,
        }
    }

    /// Returns the value, taking it, or `None` if it was erased.
    #[must_use]
    pub fn into_known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Erased => None,
        }
    }

    /// Returns whether the value was erased.
    #[must_use]
    pub fn is_erased(&self) -> bool {
        matches!(self, Self::Erased)
    }
}

impl<T> From<T> for Personal<T> {
    fn from(value: T) -> Self {
        Self::Known(value)
    }
}

/// Shows `Known(..)` or `Erased`, never the value.
impl<T> fmt::Debug for Personal<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(_) => f.write_str("Known(..)"),
            Self::Erased => f.write_str("Erased"),
        }
    }
}

thread_local! {
    /// Whether this thread is writing or reading the state of a snapshot.
    static IN_SNAPSHOT: Cell<bool> = const { Cell::new(false) };
}

/// Runs `work`, which writes or reads a snapshot's state, where a personal value may be erased.
///
/// There, a personal value is written as an array: its value, or nothing once it was erased. No
/// value can pass for an erased one then, whatever its type.
pub(crate) fn in_snapshot<T>(work: impl FnOnce() -> T) -> T {
    /// Puts back what was there before, also when `work` panics.
    struct Before(bool);
    impl Drop for Before {
        fn drop(&mut self) {
            IN_SNAPSHOT.set(self.0);
        }
    }
    let _before = Before(IN_SNAPSHOT.replace(true));
    work()
}

/// Writes a known value as the value itself, and refuses an erased one, except in a snapshot.
impl<T: Serialize> Serialize for Personal<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        if IN_SNAPSHOT.get() {
            return self.known().map_or(&[][..], std::slice::from_ref).serialize(serializer);
        }
        match self {
            Self::Known(value) => value.serialize(serializer),
            Self::Erased => Err(serde::ser::Error::custom("an erased personal value can't be written")),
        }
    }
}

/// Reads the value itself as a known value.
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Personal<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        if IN_SNAPSHOT.get() {
            let mut value = Vec::<T>::deserialize(deserializer)?;
            return match (value.pop(), value.is_empty()) {
                (Some(value), true) => Ok(Self::Known(value)),
                (None, _) => Ok(Self::Erased),
                (Some(_), false) => Err(de::Error::custom("a snapshot's personal value is one value or none")),
            };
        }
        T::deserialize(deserializer).map(Self::Known)
    }
}

/// A personal field of an event type: the key it is stored under, and the key of the tag that
/// names its subject.
///
/// `#[derive(Event)]` lists them in [`Event::PERSONAL`](crate::Event::PERSONAL) for each field
/// marked `#[personal(subject = "...")]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersonalField {
    /// The field's key in the payload.
    pub key: &'static str,
    /// The key of the event's tag that names the person the value belongs to.
    pub subject: &'static str,
}

/// The personal fields of one subject of an event, kept apart from the event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalEntry {
    /// The tag of the person the fields belong to, such as `student=42`.
    pub subject: Tag,
    /// The fields, as a JSON object, one key per field.
    pub fields: Payload,
}

/// A tag of an event whose value is personal data, with the person it belongs to.
///
/// An event returns them from [`Event::personal_tags`](crate::Event::personal_tags). They are kept
/// apart from the event, criteria select it by them, and erasing the subject deletes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalTag {
    /// The tag, from `Tag::personal`, which the feature `personal-tags` adds.
    pub tag: Tag,
    /// The tag of the person the value belongs to, such as `student=42`: the subject of one of
    /// the event's personal fields.
    pub subject: Tag,
}

/// Checks that `event` keeps its personal tags where erasing finds them: apart from its other
/// tags, each with a subject it has personal data of.
///
/// # Errors
///
/// Returns [`Error::Invalid`] naming the first tag out of place by its key, never its value.
pub(crate) fn check_tags(event: &NewEvent) -> Result<()> {
    let name = &event.name;
    if let Some(tag) = event.tags.iter().find(|tag| tag.is_personal()) {
        return Err(Error::Invalid(format!(
            "the event `{name}` has the personal tag `{}` among its tags; return it from `personal_tags`",
            tag.key
        )));
    }
    for PersonalTag { tag, subject } in &event.personal_tags {
        if !tag.is_personal() {
            return Err(Error::Invalid(format!(
                "the event `{name}` has the ordinary tag `{}` among its personal tags; make it with `Tag::personal`",
                tag.key
            )));
        }
        if !event.personal.iter().any(|entry| entry.subject == *subject) {
            return Err(Error::Invalid(format!(
                "the subject `{}` of the personal tag `{}` of `{name}` has no personal data in the event, so \
                 erasing it would leave the tag",
                subject.key, tag.key
            )));
        }
    }
    Ok(())
}

/// Returns `payload`, a payload of the event `name`, without its personal `fields`, and those
/// fields grouped by subject, each subject found among `tags`.
///
/// The event's part keeps its keys in order. A personal field the payload lacks has no part.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the payload is not a JSON object or `null`, or if a field's
/// subject is not exactly one of `tags`. The message never quotes the payload.
pub(crate) fn split(
    name: &str,
    payload: &Payload,
    fields: &[PersonalField],
    tags: &[Tag],
) -> Result<(Payload, Vec<PersonalEntry>)> {
    let mut event = Vec::new();
    let mut personal: Vec<(&Tag, Vec<(String, &RawValue)>)> = Vec::new();
    for (key, value) in entries(payload, &format!("the payload of `{name}`"))? {
        let Some(field) = fields.iter().find(|field| field.key == key) else {
            event.push((key, value));
            continue;
        };
        let mut subjects = tags.iter().filter(|tag| tag.key.as_str() == field.subject);
        let (Some(subject), None) = (subjects.next(), subjects.next()) else {
            return Err(Error::Invalid(format!(
                "the subject `{}` of the personal field `{key}` of `{name}` must be exactly one of its tags",
                field.subject
            )));
        };
        match personal.iter_mut().find(|(tag, _)| *tag == subject) {
            Some((_, fields)) => fields.push((key, value)),
            None => personal.push((subject, vec![(key, value)])),
        }
    }
    let personal = personal
        .into_iter()
        .map(|(subject, fields)| {
            Ok(PersonalEntry {
                subject: subject.clone(),
                fields: Payload::written(object(&fields)?),
            })
        })
        .collect::<Result<_>>()?;
    Ok((Payload::written(object(&event)?), personal))
}

/// Returns `payload`, an event's part as [`NewEvent::from_event`](crate::NewEvent::from_event)
/// split it, with the `known` personal fields put back and the subjects in `erased` marked as
/// erased.
///
/// Both engines check with it that an append's events with personal data can be merged, before
/// they store any.
///
/// A personal field whose subject is erased then decodes as [`Personal::Erased`]; one that is
/// missing although its subject is not erased fails to decode.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the payload or an entry's fields are not a JSON object or
/// `null`. The message never quotes them.
pub fn merge(payload: &Payload, known: &[PersonalEntry], erased: &[TagKey]) -> Result<Payload> {
    let mut fields = entries(payload, "the payload of an event with personal data")?;
    for entry in known {
        fields.extend(entries(&entry.fields, "an event's personal data")?);
    }
    Ok(Payload::merged(object(&fields)?, erased.to_vec()))
}

/// Returns the keys of `payload`, a JSON object or `null`, and their values as JSON text, in
/// order.
///
/// # Errors
///
/// Returns [`Error::Invalid`] naming `what` the payload is if it is neither, without quoting it.
fn entries<'a>(payload: &'a Payload, what: &str) -> Result<Vec<(String, &'a RawValue)>> {
    serde_json::from_str::<Entries<'a>>(payload.as_json())
        .map(|Entries(entries)| entries)
        .map_err(|_quotes_the_payload| Error::Invalid(format!("{what} must be a JSON object")))
}

/// Returns the JSON object holding `fields`, in order.
///
/// # Errors
///
/// Returns [`Error::Internal`] if a key does not serialize, which a string always does.
fn object(fields: &[(String, &RawValue)]) -> Result<String> {
    let mut json = String::from("{");
    for (index, (key, value)) in fields.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        json.push_str(&serde_json::to_string(key).map_err(|error| internal_err!("a key does not serialize: {error}"))?);
        json.push(':');
        json.push_str(value.get());
    }
    json.push('}');
    Ok(json)
}

/// A JSON object's keys and values as JSON text, in order; `null` reads as no keys.
struct Entries<'a>(Vec<(String, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Entries<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(EntriesVisitor(PhantomData))
    }
}

/// Reads a JSON object's entries in order, or `null` as none; anything else is refused.
struct EntriesVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for EntriesVisitor<'a> {
    type Value = Entries<'a>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object or null")
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(Entries(Vec::new()))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry::<String, &'de RawValue>()? {
            entries.push(entry);
        }
        Ok(Entries(entries))
    }
}

/// What a field marked `#[personal]` may be: [`Personal<T>`]. Not part of the API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a `#[personal]` field must be a `lamport::Personal<T>`, not `{Self}`",
    label = "not a `Personal<T>`"
)]
pub trait PersonalValue: Sized {
    /// Returns the value of the field `key` of the payload of `name`, whose subject is the tag
    /// `subject`; `erased` says whether that subject was erased.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if it is missing and its subject was not
    /// erased, or if its value does not fit, never quoting the value.
    fn read(name: &str, key: &str, subject: &str, value: Option<&RawValue>, erased: bool) -> Result<Self>;

    /// Writes the value under `key` with `writer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if the value was erased, or if it does not
    /// serialize, never quoting the value.
    fn write(&self, writer: &mut Writer, key: &str) -> Result<()>;
}

impl<T: Serialize + DeserializeOwned> PersonalValue for Personal<T> {
    fn read(name: &str, key: &str, subject: &str, value: Option<&RawValue>, erased: bool) -> Result<Self> {
        match value {
            Some(value) => serde_json::from_str(value.get()).map(Self::Known).map_err(|error| {
                Error::Invalid(format!(
                    "the field `{key}` of `{name}` does not fit its type ({} error)",
                    category(&error)
                ))
            }),
            None if erased => Ok(Self::Erased),
            None => Err(Error::Invalid(format!(
                "the personal field `{key}` of `{name}` is missing, although its subject `{subject}` was not erased"
            ))),
        }
    }

    fn write(&self, writer: &mut Writer, key: &str) -> Result<()> {
        match self {
            Self::Known(value) => writer.field(key, value),
            Self::Erased => Err(Error::Invalid(format!(
                "the personal field `{key}` of `{}` was erased, so the event can't be stored",
                writer.name()
            ))),
        }
    }
}

/// Recorded in each context that held a subject's personal data, when that data is erased.
///
/// It is tagged with the subject, so a processor selecting the subject's events sees it, and can
/// delete the copies of the subject's personal data its read model holds. Its payload holds the
/// subject too, an identifier as every tag value is.
///
/// # Examples
///
/// ```
/// use lamport::{Event, NewEvent, PersonalDataErased, Tag};
///
/// let erased = PersonalDataErased { subject: Tag::new("student", "42")? };
/// let event = NewEvent::from_event(&erased)?;
///
/// assert_eq!(event.tags, [Tag::new("student", "42")?]);
/// assert_eq!(PersonalDataErased::decode(&event.payload)?, erased);
/// # Ok::<(), lamport::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalDataErased {
    /// The erased subject.
    pub subject: Tag,
}

impl Event for PersonalDataErased {
    const NAME: &'static str = "lamport.PersonalDataErased";

    fn tags(&self) -> Result<Vec<Tag>> {
        Ok(vec![self.subject.clone()])
    }

    fn encode(&self) -> Result<Payload> {
        let subject = [self.subject.key.as_str(), self.subject.value.as_str()];
        let json = serde_json::to_string(&serde_json::json!({ "subject": subject }))
            .map_err(|error| Error::Invalid(format!("the erasure does not encode: {error}")))?;
        Payload::from_json(json)
    }

    fn decode(payload: &Payload) -> Result<Self> {
        let invalid = |problem: &str| {
            Error::Invalid(format!(
                "the payload of `{}` must be {{\"subject\": [key, value]}}: {problem}",
                Self::NAME
            ))
        };
        // The error names the kind of problem only: its message can quote the payload.
        let mut stored: std::collections::HashMap<String, (String, String)> =
            serde_json::from_str(payload.as_json())
                .map_err(|error| invalid(&format!("{:?} error", error.classify())))?;
        let (key, value) = stored.remove("subject").ok_or_else(|| invalid("no subject"))?;
        Ok(Self {
            subject: Tag::new(key, value)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fields::Reader;

    /// An event written by hand as `#[derive(Event)]` writes one with a personal field.
    #[derive(Debug, Clone, PartialEq)]
    struct Registered {
        student: String,
        email: Personal<String>,
    }

    impl Event for Registered {
        const NAME: &'static str = "Registered";
        const PERSONAL: &'static [PersonalField] = &[PersonalField {
            key: "email",
            subject: "student",
        }];

        fn tags(&self) -> Result<Vec<Tag>> {
            Ok(vec![Tag::new("student", &self.student)?])
        }

        fn encode(&self) -> Result<Payload> {
            let mut payload = Writer::new(Self::NAME);
            payload.field("student", &self.student)?;
            payload.personal("email", &self.email)?;
            Ok(payload.finish())
        }

        fn decode(payload: &Payload) -> Result<Self> {
            let fields = Reader::new(Self::NAME, payload)?;
            Ok(Self {
                student: fields.field("student")?,
                email: fields.personal("email", "student")?,
            })
        }
    }

    fn ada() -> Registered {
        Registered {
            student: "42".to_owned(),
            email: "ada@example.com".to_owned().into(),
        }
    }

    fn json(json: &str) -> Payload {
        Payload::from_json(json).unwrap()
    }

    fn tag(key: &str, value: &str) -> Tag {
        Tag::new(key, value).unwrap()
    }

    const STUDENT: &[PersonalField] = &[
        PersonalField {
            key: "email",
            subject: "student",
        },
        PersonalField {
            key: "name",
            subject: "student",
        },
    ];

    #[test]
    fn a_split_takes_personal_fields_out_and_keeps_the_rest_in_order() {
        let payload = json(r#"{"course":"c1","email":"ada@example.com","student":"42","name":"Ada"}"#);
        let tags = [tag("course", "c1"), tag("student", "42")];

        let (event, personal) = split("Subscribed", &payload, STUDENT, &tags).unwrap();

        assert_eq!(event.as_json(), r#"{"course":"c1","student":"42"}"#);
        assert_eq!(
            personal,
            [PersonalEntry {
                subject: tag("student", "42"),
                fields: json(r#"{"email":"ada@example.com","name":"Ada"}"#),
            }]
        );
    }

    #[test]
    fn a_split_gives_each_subject_its_own_entry() {
        let payload = json(r#"{"from":"1","to":"2","sender":"Ada","recipient":"Bob"}"#);
        let fields = [
            PersonalField {
                key: "sender",
                subject: "from",
            },
            PersonalField {
                key: "recipient",
                subject: "to",
            },
        ];

        let (event, personal) = split("Sent", &payload, &fields, &[tag("from", "1"), tag("to", "2")]).unwrap();

        assert_eq!(event.as_json(), r#"{"from":"1","to":"2"}"#);
        assert_eq!(
            personal,
            [
                PersonalEntry {
                    subject: tag("from", "1"),
                    fields: json(r#"{"sender":"Ada"}"#),
                },
                PersonalEntry {
                    subject: tag("to", "2"),
                    fields: json(r#"{"recipient":"Bob"}"#),
                },
            ]
        );
    }

    #[test]
    fn a_split_refuses_a_subject_that_is_not_exactly_one_tag_without_quoting_the_payload() {
        let payload = json(r#"{"email":"ada@example.com"}"#);

        for tags in [
            vec![tag("course", "c1")],
            vec![tag("student", "1"), tag("student", "2")],
        ] {
            assert_eq!(
                split("Subscribed", &payload, STUDENT, &tags).map(|_| ()),
                Err(Error::Invalid(
                    "the subject `student` of the personal field `email` of `Subscribed` must be exactly one \
                     of its tags"
                        .to_owned()
                ))
            );
        }
    }

    #[test]
    fn a_new_event_keeps_its_personal_fields_apart() {
        let new = NewEvent::from_event(&ada()).unwrap();

        assert_eq!(new.payload.as_json(), r#"{"student":"42"}"#);
        assert_eq!(
            new.personal,
            [PersonalEntry {
                subject: tag("student", "42"),
                fields: json(r#"{"email":"ada@example.com"}"#),
            }]
        );
    }

    #[test]
    fn a_merged_payload_decodes_as_the_event_appended() {
        let new = NewEvent::from_event(&ada()).unwrap();

        let merged = merge(&new.payload, &new.personal, &[]).unwrap();

        assert_eq!(Registered::decode(&merged).unwrap(), ada());
    }

    #[test]
    fn a_field_of_an_erased_subject_decodes_as_erased() {
        let new = NewEvent::from_event(&ada()).unwrap();

        let merged = merge(&new.payload, &[], &[TagKey::new("student").unwrap()]).unwrap();

        let decoded = Registered::decode(&merged).unwrap();
        assert_eq!(decoded.email, Personal::Erased);
        assert_eq!(decoded.student, "42");
    }

    #[test]
    fn a_field_missing_although_its_subject_was_not_erased_fails_to_decode() {
        let new = NewEvent::from_event(&ada()).unwrap();

        let merged = merge(&new.payload, &[], &[TagKey::new("course").unwrap()]).unwrap();

        assert_eq!(
            Registered::decode(&merged),
            Err(Error::Invalid(
                "the personal field `email` of `Registered` is missing, although its subject `student` was not erased"
                    .to_owned()
            ))
        );
    }

    #[test]
    fn an_erased_value_is_never_written() {
        let erased = Registered {
            email: Personal::Erased,
            ..ada()
        };

        let error = NewEvent::from_event(&erased).unwrap_err();

        assert_eq!(
            error,
            Error::Invalid(
                "the personal field `email` of `Registered` was erased, so the event can't be stored".to_owned()
            )
        );
        assert_eq!(
            serde_json::to_string(&Personal::<String>::Erased).map_err(|error| error.to_string()),
            Err("an erased personal value can't be written".to_owned())
        );
        assert_eq!(serde_json::to_string(&Personal::Known(7)).unwrap(), "7");
    }

    #[test]
    fn debug_never_shows_a_personal_value() {
        assert_eq!(format!("{:?}", ada().email), "Known(..)");
        assert!(!format!("{:?}", ada()).contains("ada@"));
    }
}
