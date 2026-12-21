//! Positions, and the checked names that identify contexts, events, and tags.

use std::fmt;

use crate::{Error, Result};

/// The most bytes a context name, event name, tag key, or tag value may have.
const MAX_NAME_BYTES: usize = 255;

/// A place in a context's sequence of events. Positions start at zero and have no gaps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Position(u64);

impl Position {
    /// The position of the first event of every context.
    pub const ZERO: Self = Self(0);

    /// Returns the position with the given number.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the position's number.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Checks the rule every name follows: not empty, at most 255 bytes, no control characters.
///
/// # Errors
///
/// Returns [`Error::Invalid`], naming the `kind` of name, if `value` breaks the rule.
fn checked(kind: &str, article: &str, value: String) -> Result<String> {
    if value.is_empty() {
        return Err(Error::Invalid(format!("{article} {kind} must not be empty")));
    }
    if value.len() > MAX_NAME_BYTES {
        return Err(Error::Invalid(format!(
            "{article} {kind} must be at most {MAX_NAME_BYTES} bytes, not {}",
            value.len()
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(Error::Invalid(format!(
            "{article} {kind} must not contain control characters"
        )));
    }
    Ok(value)
}

macro_rules! name {
    ($(#[$doc:meta])* $name:ident, $article:literal $kind:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            #[doc = concat!("Returns the ", $kind, " `value`.")]
            ///
            /// # Errors
            ///
            /// Returns [`Error::Invalid`] if `value` is empty, longer than 255 bytes, or contains
            /// a control character.
            pub fn new(value: impl Into<String>) -> Result<Self> {
                checked($kind, $article, value.into()).map(Self)
            }

            #[doc = concat!("Returns the ", $kind, " as a string.")]
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

name!(
    /// Who a request was sent by: the id of the user that the application authenticated, as text.
    Actor,
    "an" "actor"
);
name!(
    /// The identifier under which an append is made at most once, such as a command's
    /// idempotency key.
    AppendId,
    "an" "append id"
);
name!(
    /// The name of a command, such as `Subscribe`, which a durable command is run by.
    CommandName,
    "a" "command name"
);

name!(
    /// The name of an event processor, such as `CourseRoster`, which its checkpoint is kept
    /// under.
    ProcessorName,
    "a" "processor name"
);
name!(
    /// The name of a context: a sequence of events with positions of its own.
    ContextName,
    "a" "context name"
);
name!(
    /// The id of a request, such as its `X-Request-Id`, which everything it led to shares.
    CorrelationId,
    "a" "correlation id"
);
name!(
    /// The name of an event, such as `StudentSubscribed`.
    EventName,
    "an" "event name"
);
name!(
    /// The key of a tag, such as `course`.
    TagKey,
    "a" "tag key"
);
name!(
    /// The value of a tag, such as a course's identifier.
    TagValue,
    "a" "tag value"
);

impl Default for ContextName {
    /// Returns the context named `lamport`, which applications use unless they name another.
    fn default() -> Self {
        Self("lamport".to_owned())
    }
}

/// A key/value label on an event. Criteria select events by their tags.
///
/// A tag's value is an identifier, kept with the event for good. With the feature
/// `personal-tags`, `Tag::personal` returns a tag whose value is personal data, such as an email
/// address: it is kept apart, and erasing its subject deletes it. The two kinds never match each
/// other, even with the same key and value.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tag {
    /// The tag's key.
    pub key: TagKey,
    /// The tag's value.
    pub value: TagValue,
    /// Whether the value is personal data.
    personal: bool,
}

impl Tag {
    /// Returns the tag `key`=`value`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the key or the value breaks the rule for names: not empty,
    /// at most 255 bytes, no control characters.
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Result<Self> {
        Ok(Self {
            key: TagKey::new(key)?,
            value: TagValue::new(value)?,
            personal: false,
        })
    }

    /// Returns the personal tag `key`=`value`, whose value is personal data.
    ///
    /// A criterion names one to select the events that carry it, such as the registration of an
    /// email address, and an event carries one through a field marked
    /// `#[tag(personal, subject = "...")]`. The value is matched as written: normalize it first,
    /// such as by lowercasing an address, wherever it is tagged or looked up.
    ///
    /// Personal tags need the context's personal data on the context's own connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use lamport::{Criterion, Tag};
    ///
    /// let registered = Criterion {
    ///     tags: vec![Tag::personal("email", "ada@example.com")?],
    ///     ..Criterion::default()
    /// };
    ///
    /// assert_ne!(registered.tags, [Tag::new("email", "ada@example.com")?]);
    /// # Ok::<(), lamport::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the key or the value breaks the rule for names, without
    /// quoting the value.
    #[cfg(feature = "personal-tags")]
    pub fn personal(key: impl Into<String>, value: impl Into<String>) -> Result<Self> {
        Ok(Self {
            personal: true,
            ..Self::new(key, value)?
        })
    }

    /// Returns whether the tag's value is personal data.
    #[must_use]
    pub fn is_personal(&self) -> bool {
        self.personal
    }
}

/// Shows the key and the value, but for a personal tag never its value.
impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut tag = f.debug_struct("Tag");
        tag.field("key", &self.key);
        if self.personal {
            tag.field("value", &format_args!("<personal>"));
        } else {
            tag.field("value", &self.value);
        }
        tag.finish()
    }
}
