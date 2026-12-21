//! How large an event, or a durable command, may be.

use serde_json::Value;

use crate::event::NewEvent;
use crate::inbox::NewCommand;
use crate::{Error, Result};

/// The most a store keeps in one event or one durable command.
///
/// A command's fields come from a client's request, so without these limits a client would decide
/// how much a context stores, and how many index rows one event writes. An application sets them
/// with `LAMPORT_MAX_PAYLOAD_BYTES` and `LAMPORT_MAX_TAGS`; a store built in code starts from the
/// same defaults.
///
/// # Examples
///
/// ```
/// use lamport::Limits;
///
/// let limits = Limits { max_tags: 8, ..Limits::default() };
///
/// assert_eq!(limits.max_payload_bytes, 65_536);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest payload of an event or a durable command, in bytes of its JSON; by default
    /// 65,536. The logged context values kept with a durable command have the same limit, apart
    /// from its payload.
    pub max_payload_bytes: usize,
    /// The most tags one event carries, personal tags included; by default 32.
    pub max_tags: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_payload_bytes: 64 * 1024,
            max_tags: 32,
        }
    }
}

impl Limits {
    /// Checks that each of `events` is within the limits.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for the first event over one. The message gives the event's name
    /// and size, never its content.
    pub(crate) fn check(self, events: &[NewEvent]) -> Result<()> {
        for NewEvent {
            name,
            tags,
            payload,
            personal,
            personal_tags,
        } in events
        {
            let bytes =
                payload.as_json().len() + personal.iter().map(|entry| entry.fields.as_json().len()).sum::<usize>();
            if bytes > self.max_payload_bytes {
                return Err(Error::Invalid(format!(
                    "the event `{name}` has a payload of {bytes} bytes, over the limit of {}",
                    self.max_payload_bytes
                )));
            }
            let tags = tags.len() + personal_tags.len();
            if tags > self.max_tags {
                return Err(Error::Invalid(format!(
                    "the event `{name}` has {tags} tags, over the limit of {}",
                    self.max_tags
                )));
            }
        }
        Ok(())
    }

    /// Checks that `command`, and the logged context values kept with it, are within the limit,
    /// for the store.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if one is over it. The message gives the command's name and the
    /// size, never the content.
    #[doc(hidden)]
    pub fn __check_command(self, command: &NewCommand) -> Result<()> {
        let (name, limit) = (&command.name, self.max_payload_bytes);
        let bytes = command.payload.as_json().len();
        if bytes > limit {
            return Err(Error::Invalid(format!(
                "the command `{name}` has a payload of {bytes} bytes, over the limit of {limit}"
            )));
        }
        let bytes = Value::from(command.log_context.clone()).to_string().len();
        if bytes > limit {
            return Err(Error::Invalid(format!(
                "the logged context values kept with the command `{name}` are {bytes} bytes, over the limit of \
                 {limit}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EventName, Payload, PersonalEntry, Tag};

    #[test]
    fn an_events_personal_data_counts_toward_its_payload_limit() {
        let event = NewEvent {
            name: EventName::new("Registered").unwrap(),
            tags: vec![Tag::new("student", "42").unwrap()],
            payload: Payload::from_json(r#"{"student":"42"}"#).unwrap(),
            personal: vec![PersonalEntry {
                subject: Tag::new("student", "42").unwrap(),
                fields: Payload::from_json(r#"{"email":"ada@example.com"}"#).unwrap(),
            }],
            personal_tags: Vec::new(),
        };
        let limits = Limits {
            max_payload_bytes: 30,
            ..Limits::default()
        };

        assert_eq!(
            limits.check(&[event]),
            Err(Error::Invalid(
                "the event `Registered` has a payload of 43 bytes, over the limit of 30".to_owned()
            ))
        );
    }
}
