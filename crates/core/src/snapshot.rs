//! Snapshots of a decider's state, so a command folds only the events since the last one.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use crate::criteria::Criterion;
use crate::memory::Selection;
use crate::names::{CommandName, ContextName, EventName, Position};
use crate::personal::in_snapshot;
use crate::{Error, Result};

/// How a decider's state is kept in snapshots: the state's version and when to write one.
///
/// A decider opts in by returning `Some` from [`Decider::snapshots`](crate::Decider::snapshots).
/// A command then starts from the latest snapshot of its state, if there is one, and folds only
/// the events appended since. One that is missing, of another version, or no longer decodes is
/// ignored, and the command folds every event, as it would without snapshots.
///
/// Commands with the same criteria share a snapshot, so a snapshotted decider's
/// [`evolve`](crate::Decider::evolve) must depend only on the events, never on the command's
/// other fields.
///
/// # Examples
///
/// ```
/// use lamport::{Decider, Events, Snapshots, StoredEvent};
///
/// #[derive(Default, serde::Serialize, serde::Deserialize)]
/// struct Balance {
///     cents: i64,
/// }
///
/// struct Withdraw {
///     account: String,
///     cents: i64,
/// }
///
/// impl Decider for Withdraw {
///     const NAME: &'static str = "Withdraw";
///     type State = Balance;
///     type Rejection = String;
///
///     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> {
///         Ok(vec![])
///     }
///
///     fn evolve(&self, state: Balance, _event: &StoredEvent) -> lamport::Result<Balance> {
///         Ok(state)
///     }
///
///     fn decide(&self, _state: &Balance) -> Result<Events, String> {
///         Ok(Events::none())
///     }
///
///     fn snapshots() -> Option<Snapshots<Balance>> {
///         Some(Snapshots::version(1).after(500))
///     }
/// }
/// ```
pub struct Snapshots<S> {
    version: u32,
    after: Option<u32>,
    encode: fn(&S) -> serde_json::Result<String>,
    decode: fn(&str) -> serde_json::Result<S>,
}

impl<S> Snapshots<S> {
    /// Returns snapshots of a state whose shape is `version`.
    ///
    /// Raise the version whenever the state's fields change, or [`evolve`](crate::Decider::evolve)
    /// folds the same events into something else: snapshots of another version are ignored, so
    /// the first command after a deploy folds every event and writes a new one. Without a new
    /// version, an old snapshot that still decodes, as one usually does after a field is removed
    /// or an optional one added, is folded on as if it were current.
    #[must_use]
    pub fn version(version: u32) -> Self
    where
        S: Serialize + DeserializeOwned,
    {
        Self {
            version,
            after: None,
            encode: |state| in_snapshot(|| serde_json::to_string(state)),
            decode: |json| in_snapshot(|| serde_json::from_str(json)),
        }
    }

    /// Writes a snapshot once a command folds `events` events past its starting point.
    ///
    /// Without it, the threshold is `LAMPORT_SNAPSHOT_EVERY`, by default 100. Zero counts as
    /// one.
    #[must_use]
    pub fn after(mut self, events: u32) -> Self {
        self.after = Some(events.max(1));
        self
    }

    /// Returns the state's version.
    #[doc(hidden)]
    #[must_use]
    pub fn number(&self) -> u32 {
        self.version
    }

    /// Returns the decider's own threshold, if it sets one.
    #[doc(hidden)]
    #[must_use]
    pub fn threshold(&self) -> Option<u32> {
        self.after
    }

    /// Returns `state` as JSON.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the state does not serialize, without the state.
    #[doc(hidden)]
    pub fn encode(&self, state: &S) -> Result<String> {
        (self.encode)(state).map_err(|error| {
            Error::Invalid(format!(
                "a snapshot's state does not serialize ({:?})",
                error.classify()
            ))
        })
    }

    /// Returns the state that `json` holds.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `json` does not decode as the state, without the JSON.
    #[doc(hidden)]
    pub fn decode(&self, json: &str) -> Result<S> {
        // serde's message can quote the state, so only where it failed is kept.
        (self.decode)(json).map_err(|error| {
            Error::Invalid(format!(
                "a snapshot's state does not decode, at line {} column {}",
                error.line(),
                error.column()
            ))
        })
    }

    /// Returns the key of the snapshot that commands named `command`, with `criteria`, share in
    /// `context`.
    #[doc(hidden)]
    #[must_use]
    pub fn key(&self, context: &ContextName, command: &str, criteria: &[Criterion]) -> SnapshotKey {
        let mut bytes = b"lamport snapshot key 1\0".to_vec();
        field(&mut bytes, context.as_str().as_bytes());
        field(&mut bytes, command.as_bytes());
        bytes.extend(self.version.to_be_bytes());
        // Criteria are a set, as are each one's names and tags: their order and repeats select
        // the same events, so they make the same key.
        let mut encoded: Vec<Vec<u8>> = criteria.iter().map(encode_criterion).collect();
        encoded.sort();
        encoded.dedup();
        count(&mut bytes, encoded.len());
        for criterion in &encoded {
            field(&mut bytes, criterion);
        }
        SnapshotKey(Sha256::digest(&bytes).into())
    }
}

/// Returns `criterion` as bytes, its names and tags sorted and without repeats.
fn encode_criterion(criterion: &Criterion) -> Vec<u8> {
    let mut names: Vec<&str> = criterion.names.iter().map(EventName::as_str).collect();
    names.sort_unstable();
    names.dedup();
    let mut tags: Vec<_> = criterion.tags.iter().collect();
    tags.sort_unstable();
    tags.dedup();
    let mut bytes = Vec::new();
    count(&mut bytes, names.len());
    for name in names {
        field(&mut bytes, name.as_bytes());
    }
    count(&mut bytes, tags.len());
    for tag in tags {
        // No key holds a control character, so this field never reads as an ordinary tag's key.
        if tag.is_personal() {
            field(&mut bytes, b"\0");
        }
        field(&mut bytes, tag.key.as_str().as_bytes());
        field(&mut bytes, tag.value.as_str().as_bytes());
    }
    bytes
}

/// Writes `bytes` after their length, so where one field ends is never ambiguous.
fn field(to: &mut impl Extend<u8>, bytes: &[u8]) {
    count(to, bytes.len());
    to.extend(bytes.iter().copied());
}

/// Writes `n` as eight bytes.
fn count(to: &mut impl Extend<u8>, n: usize) {
    to.extend((n as u64).to_be_bytes());
}

impl<S> Clone for Snapshots<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for Snapshots<S> {}

impl<S> fmt::Debug for Snapshots<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshots")
            .field("version", &self.version)
            .field("after", &self.after)
            .finish_non_exhaustive()
    }
}

/// The key of one snapshot: the SHA-256 of its context, command name, version, and criteria.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotKey([u8; 32]);

impl SnapshotKey {
    /// Returns the key's 32 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for SnapshotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// A snapshot to keep: a command's state after every selected event before `head`.
///
/// Its `Debug` output leaves the state out, as it does events' payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct NewSnapshot {
    /// The snapshot's key, from [`Snapshots::key`].
    pub key: SnapshotKey,
    /// The name of the command whose state it is.
    pub command: CommandName,
    /// The version of the state's shape.
    pub version: u32,
    /// The criteria the state was folded from, kept so the snapshots that mention a tag can
    /// be found.
    pub criteria: Vec<Criterion>,
    /// The head of the context when the events were read: the state holds every selected event
    /// before it.
    pub head: Position,
    /// The state, as JSON.
    pub state: String,
}

impl fmt::Debug for NewSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSnapshot")
            .field("key", &self.key)
            .field("command", &self.command)
            .field("version", &self.version)
            .field("criteria", &self.criteria)
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

/// A kept snapshot: a state, as JSON, and the head of the context when it was folded.
///
/// Its `Debug` output leaves the state out, as it does events' payloads.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredSnapshot {
    /// The head of the context when the events were read: the state holds every selected event
    /// before it.
    pub head: Position,
    /// The state, as JSON.
    pub state: String,
}

impl fmt::Debug for StoredSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSnapshot")
            .field("head", &self.head)
            .finish_non_exhaustive()
    }
}

/// What a read from a snapshot found: the snapshot, if there is one, and the selected events
/// from its head on, or from the first position without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FromSnapshot {
    /// The snapshot, unless there is none or its head is past the context's head.
    pub snapshot: Option<StoredSnapshot>,
    /// The selected events after the snapshot, with the context's head.
    pub selection: Selection,
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::names::Tag;

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    struct Seats {
        taken: u32,
        students: Vec<String>,
    }

    fn snapshots(version: u32) -> Snapshots<Seats> {
        Snapshots::version(version)
    }

    fn context(name: &str) -> ContextName {
        ContextName::new(name).unwrap()
    }

    fn criterion(names: &[&str], tags: &[(&str, &str)]) -> Criterion {
        Criterion {
            names: names.iter().map(|name| EventName::new(*name).unwrap()).collect(),
            tags: tags
                .iter()
                .map(|(key, value)| Tag::new(*key, *value).unwrap())
                .collect(),
        }
    }

    fn course(id: &str) -> Vec<Criterion> {
        vec![criterion(&["StudentSubscribed", "CourseCreated"], &[("course", id)])]
    }

    #[test]
    fn the_key_is_the_same_for_the_same_snapshot() {
        let key = snapshots(1).key(&context("lamport"), "Subscribe", &course("c1"));

        assert_eq!(key, snapshots(1).key(&context("lamport"), "Subscribe", &course("c1")));
        assert_eq!(key.to_string().len(), 64);
    }

    #[test]
    fn the_key_differs_by_context_command_version_and_criteria() {
        let key = snapshots(1).key(&context("lamport"), "Subscribe", &course("c1"));

        for other in [
            snapshots(1).key(&context("billing"), "Subscribe", &course("c1")),
            snapshots(1).key(&context("lamport"), "Unsubscribe", &course("c1")),
            snapshots(2).key(&context("lamport"), "Subscribe", &course("c1")),
            snapshots(1).key(&context("lamport"), "Subscribe", &course("c2")),
            snapshots(1).key(&context("lamport"), "Subscribe", &[]),
        ] {
            assert_ne!(key, other);
        }
    }

    #[test]
    fn where_one_field_ends_and_the_next_begins_changes_the_key() {
        assert_ne!(
            snapshots(1).key(&context("ab"), "c", &[]),
            snapshots(1).key(&context("a"), "bc", &[])
        );
        assert_ne!(
            snapshots(1).key(&context("lamport"), "Subscribe", &[criterion(&["a", "b"], &[])]),
            snapshots(1).key(
                &context("lamport"),
                "Subscribe",
                &[criterion(&["a"], &[]), criterion(&["b"], &[])]
            )
        );
        assert_ne!(
            snapshots(1).key(&context("lamport"), "Subscribe", &[criterion(&[], &[("a", "b=c")])]),
            snapshots(1).key(&context("lamport"), "Subscribe", &[criterion(&[], &[("a=b", "c")])])
        );
    }

    #[test]
    fn criteria_that_select_the_same_events_share_a_key() {
        let key = snapshots(1).key(
            &context("lamport"),
            "Subscribe",
            &[
                criterion(&["A", "B"], &[("course", "c1"), ("term", "t1")]),
                criterion(&["C"], &[]),
            ],
        );

        assert_eq!(
            key,
            snapshots(1).key(
                &context("lamport"),
                "Subscribe",
                &[
                    criterion(&["C"], &[]),
                    criterion(&["B", "A", "B"], &[("term", "t1"), ("course", "c1")]),
                    criterion(&["C"], &[]),
                ],
            )
        );
    }

    #[test]
    fn the_key_never_changes_between_releases() {
        // Keys are stored: a release that changes them orphans every snapshot.
        assert_eq!(
            snapshots(1)
                .key(&context("lamport"), "Subscribe", &course("c1"))
                .to_string(),
            "ff20147a793b5d7ea33494fe41fe66a77c0c9c9d21d64609869269cf22b672f0"
        );
    }

    #[test]
    fn a_state_encodes_and_decodes() {
        let seats = Seats {
            taken: 2,
            students: vec!["ada".into(), "grace".into()],
        };
        let json = snapshots(1).encode(&seats).unwrap();

        assert_eq!(snapshots(1).decode(&json).unwrap(), seats);
    }

    #[test]
    fn a_state_that_does_not_decode_is_refused_without_quoting_it() {
        let Err(Error::Invalid(message)) = snapshots(1).decode(r#"{"taken":"s3cret","students":[]}"#) else {
            panic!("an undecodable state must be refused");
        };

        assert!(!message.contains("s3cret"), "{message}");
    }

    #[test]
    fn a_decider_may_set_its_own_threshold_of_at_least_one() {
        assert_eq!(snapshots(1).threshold(), None);
        assert_eq!(snapshots(1).after(500).threshold(), Some(500));
        assert_eq!(snapshots(1).after(0).threshold(), Some(1));
        assert_eq!(snapshots(7).after(500).number(), 7);
    }
}
