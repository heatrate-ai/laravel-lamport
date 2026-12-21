//! What `#[derive(Event)]` and `#[derive(Command)]` write and read a payload with: one JSON
//! object, one key per field.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::Serialize;
use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::event::{Payload, category};
use crate::names::TagKey;
use crate::personal::PersonalValue;
use crate::{Error, Result};

/// Writes an event's or a command's payload as a JSON object, one field at a time, in the order given.
#[derive(Debug)]
pub struct Writer {
    name: &'static str,
    json: String,
}

impl Writer {
    /// Returns a writer for a payload of the event or command named `name`.
    #[must_use]
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            json: String::from("{"),
        }
    }

    /// Writes `value` under `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if `value` does not serialize to JSON, or if
    /// the JSON it serializes to does not read back as a `T`, such as a float that is not finite,
    /// which JSON writes as `null`. A payload that is stored can always be read. The message
    /// leaves out the error's text, which may quote the data.
    pub fn field<T: Serialize + DeserializeOwned>(&mut self, key: &str, value: &T) -> Result<()> {
        let invalid = |error: &serde_json::Error| {
            Error::Invalid(format!(
                "the field `{key}` of `{}` does not serialize to JSON ({})",
                self.name,
                category(error)
            ))
        };
        let key_json = serde_json::to_string(key).map_err(|error| invalid(&error))?;
        let value_json = serde_json::to_string(value).map_err(|error| invalid(&error))?;
        // ponytail: every field is read back once as it is written. A serializer that refuses
        // non-finite floats would save the read if encoding ever shows in a profile.
        if serde_json::from_str::<T>(&value_json).is_err() {
            return Err(Error::Invalid(format!(
                "the field `{key}` of `{}` does not read back from the JSON it writes, as a float that is \
                 not finite would not",
                self.name
            )));
        }
        if self.json.len() > 1 {
            self.json.push(',');
        }
        self.json.push_str(&key_json);
        self.json.push(':');
        self.json.push_str(&value_json);
        Ok(())
    }

    /// Writes the personal field `value` under `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if `value` was erased, or as
    /// [`field`](Self::field) does.
    pub fn personal<P: PersonalValue>(&mut self, key: &str, value: &P) -> Result<()> {
        value.write(self, key)
    }

    /// Returns the name of the event or command whose payload this writes.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the payload written.
    #[must_use]
    pub fn finish(mut self) -> Payload {
        self.json.push('}');
        Payload::written(self.json)
    }
}

/// Reads an event's or a command's fields from its payload, a JSON object, one key at a time.
#[derive(Debug)]
pub struct Reader<'a> {
    name: &'static str,
    fields: HashMap<String, &'a RawValue>,
    erased: &'a [TagKey],
}

impl<'a> Reader<'a> {
    /// Returns a reader of `payload`, a payload of the event or command named `name`.
    ///
    /// # Errors
    ///
    /// A payload of `null`, as a struct without fields is stored, reads as an object without
    /// keys, so fields added to the struct later read as missing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the payload is neither a JSON object nor `null`, or if it holds
    /// a key twice. The error's text, which may quote the payload, is left out.
    pub fn new(name: &'static str, payload: &'a Payload) -> Result<Self> {
        let Object { fields, repeated } = serde_json::from_str(payload.as_json())
            .map_err(|_quotes_the_payload| Error::Invalid(format!("the payload of `{name}` is not a JSON object")))?;
        if let Some(key) = repeated {
            return Err(Error::Invalid(format!(
                "the payload of `{name}` holds the key `{key}` twice"
            )));
        }
        Ok(Self {
            name,
            fields,
            erased: payload.erased(),
        })
    }

    /// Returns the personal field stored under `key`, whose subject is the tag keyed `subject`:
    /// [`Personal::Erased`](crate::Personal::Erased) if the payload lacks it because that subject
    /// was erased.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if it is missing although its subject was not
    /// erased, or if its value does not fit, without the value.
    pub fn personal<P: PersonalValue>(&self, key: &str, subject: &str) -> Result<P> {
        let erased = self.erased.iter().any(|erased| erased.as_str() == subject);
        P::read(self.name, key, subject, self.fields.get(key).copied(), erased)
    }

    /// Returns the field stored under `key`; a missing key reads as `None` for an `Option`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if it is missing and not an `Option`, or if its
    /// value does not fit `T`, without the value.
    pub fn field<T: DeserializeOwned>(&self, key: &str) -> Result<T> {
        match self.fields.get(key) {
            Some(value) => self.parse(key, value),
            None => T::deserialize(Missing)
                .map_err(|_missing| Error::Invalid(format!("the field `{key}` of `{}` is missing", self.name))),
        }
    }

    /// Returns the field stored under `key`, or `T::default()` if the payload lacks it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if its value does not fit `T`, without the
    /// value.
    pub fn field_or_default<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        self.fields
            .get(key)
            .map_or_else(|| Ok(T::default()), |value| self.parse(key, value))
    }

    /// Returns the field `key`'s `value` as a `T`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the field if `value` does not fit `T`, without the value.
    fn parse<T: DeserializeOwned>(&self, key: &str, value: &RawValue) -> Result<T> {
        serde_json::from_str(value.get()).map_err(|error| {
            Error::Invalid(format!(
                "the field `{key}` of `{}` does not fit its type ({} error)",
                self.name,
                category(&error)
            ))
        })
    }
}

/// A payload's keys and their values as JSON text, and the first key it holds twice.
struct Object<'a> {
    fields: HashMap<String, &'a RawValue>,
    repeated: Option<String>,
}

impl<'de: 'a, 'a> Deserialize<'de> for Object<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(ObjectVisitor(PhantomData))
    }
}

/// Reads a JSON object, or `null` as an object without keys; anything else is refused.
struct ObjectVisitor<'a>(PhantomData<&'a ()>);

impl<'de: 'a, 'a> Visitor<'de> for ObjectVisitor<'a> {
    type Value = Object<'a>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object or null")
    }

    fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(Object {
            fields: HashMap::new(),
            repeated: None,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut object = Object {
            fields: HashMap::new(),
            repeated: None,
        };
        while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
            match object.fields.entry(key) {
                Entry::Occupied(taken) => {
                    object.repeated.get_or_insert_with(|| taken.key().clone());
                }
                Entry::Vacant(free) => {
                    free.insert(value);
                }
            }
        }
        Ok(object)
    }
}

/// A field the payload lacks: `Option` reads it as `None`, as serde's own derive does, and every
/// other type refuses it.
struct Missing;

impl<'de> Deserializer<'de> for Missing {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> std::result::Result<V::Value, Self::Error> {
        Err(de::Error::custom("missing field"))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> std::result::Result<V::Value, Self::Error> {
        visitor.visit_none()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit
        unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}
