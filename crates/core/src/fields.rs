//! What `#[derive(Event)]` and `#[derive(DurableCommand)]` write and read a payload with: one JSON
//! object, one key per field.

use std::collections::HashMap;

use serde::Serialize;
use serde::de::{self, DeserializeOwned, Deserializer, Visitor};
use serde_json::value::RawValue;

use crate::event::{Payload, category};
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
    /// Returns [`Error::Invalid`] naming the field if `value` does not serialize to JSON, without
    /// the error's text, which may quote its data.
    pub fn field<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<()> {
        let invalid = |error: &serde_json::Error| {
            Error::Invalid(format!(
                "the field `{key}` of `{}` does not serialize to JSON ({})",
                self.name,
                category(error)
            ))
        };
        let key_json = serde_json::to_string(key).map_err(|error| invalid(&error))?;
        let value_json = serde_json::to_string(value).map_err(|error| invalid(&error))?;
        if self.json.len() > 1 {
            self.json.push(',');
        }
        self.json.push_str(&key_json);
        self.json.push(':');
        self.json.push_str(&value_json);
        Ok(())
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
}

impl<'a> Reader<'a> {
    /// Returns a reader of `payload`, a payload of the event or command named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the payload is not a JSON object. A payload is always one
    /// JSON value, so that is the only way it can fail, and the error's text, which may quote the
    /// payload, is left out.
    pub fn new(name: &'static str, payload: &'a Payload) -> Result<Self> {
        let fields = serde_json::from_str(payload.as_json())
            .map_err(|_quotes_the_payload| Error::Invalid(format!("the payload of `{name}` is not a JSON object")))?;
        Ok(Self { name, fields })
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
