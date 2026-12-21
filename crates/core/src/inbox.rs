//! Durable commands as the inbox keeps them: submitted under an idempotency key, run later.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::personal::{PersonalEntry, PersonalField, split};
use crate::{Actor, AppendId, CommandName, CorrelationId, Decider, Error, Payload, Result, Tag, TagKey, TraceContext};

/// The identifier the inbox gives a submitted command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CommandId(i64);

impl CommandId {
    /// Returns the identifier with the given number.
    #[must_use]
    pub const fn new(value: i64) -> Self {
        Self(value)
    }

    /// Returns the identifier's number.
    #[must_use]
    pub const fn value(self) -> i64 {
        self.0
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a submitted command stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandStatus {
    /// Waiting to run, or running under a lease.
    Pending,
    /// Ran and appended what it decided.
    Done,
    /// Ran and refused.
    Rejected,
    /// Kept failing, and has a dead letter.
    Dead,
}

impl CommandStatus {
    /// Returns the status as the inbox stores it: `pending`, `done`, `rejected`, or `dead`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Rejected => "rejected",
            Self::Dead => "dead",
        }
    }
}

impl fmt::Display for CommandStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CommandStatus {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "done" => Ok(Self::Done),
            "rejected" => Ok(Self::Rejected),
            "dead" => Ok(Self::Dead),
            _ => Err(Error::Internal(format!("the inbox holds the unknown status `{value}`"))),
        }
    }
}

/// A command to submit to the inbox: who sent it, its idempotency key, its name, and its payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommand {
    /// Who submits the command, or `None` for an anonymous request.
    pub actor: Option<Actor>,
    /// The key that names the request; the inbox holds one command per actor and key. Anonymous
    /// requests share their keys, as if one actor sent them all.
    pub key: AppendId,
    /// The command's name, which the worker runs it by.
    pub name: CommandName,
    /// The command's fields, but its personal ones.
    pub payload: Payload,
    /// The command's personal fields, one entry per subject, which the inbox keeps apart from
    /// its payload and merges back when the command is claimed.
    pub personal: Vec<PersonalEntry>,
    /// The id of the request the command is submitted in.
    pub correlation: Option<CorrelationId>,
    /// The values the request's log lines carry, which those of the command's attempts carry too.
    pub log_context: Map<String, Value>,
    /// The trace the command is submitted in, which its attempts continue.
    pub trace: Option<TraceContext>,
}

impl NewCommand {
    /// Returns `command` as the inbox keeps it, submitted by `actor` under `key`, outside a
    /// request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the command's name breaks the rule for names, or if its
    /// [`encode`](Command::encode) fails.
    pub fn from_command<C: Command>(command: &C, actor: Option<Actor>, key: AppendId) -> Result<Self> {
        let payload = command.encode()?;
        let (payload, personal) = if C::PERSONAL.is_empty() {
            (payload, Vec::new())
        } else {
            split(C::NAME, &payload, C::PERSONAL, &command.subjects()?)?
        };
        Ok(Self {
            actor,
            key,
            name: CommandName::new(C::NAME)?,
            payload,
            personal,
            correlation: None,
            log_context: Map::new(),
            trace: None,
        })
    }
}

/// A command as Lamport stores it: it writes itself as a payload and reads itself back.
///
/// A `Command` is a [`Decider`] that can also wait in the inbox. [`lamport::submit`] stores a durable command's payload, and a worker reads it back to run the
/// command, perhaps after a later release changed the type. `#[derive(Command)]` writes both,
/// one JSON key per field, as `#[derive(Event)]` does for events; by hand, any JSON will do.
/// `Commands::add_command` registers only commands that implement it.
///
/// [`lamport::submit`]: https://docs.rs/laravel-lamport/latest/lamport/fn.submit.html
///
/// # Examples
///
/// ```
/// use lamport::{Command, Error, Payload};
///
/// struct Subscribe {
///     course: String,
/// }
/// # impl lamport::Decider for Subscribe {
/// #     const NAME: &'static str = "Subscribe";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
///
/// impl Command for Subscribe {
///     fn encode(&self) -> lamport::Result<Payload> {
///         Payload::from_json(serde_json::json!({ "course": self.course }).to_string())
///     }
///
///     fn decode(payload: &Payload) -> lamport::Result<Self> {
///         let value: serde_json::Value =
///             serde_json::from_str(payload.as_json()).map_err(|_quotes_it| Error::Invalid("not JSON".into()))?;
///         let course = value["course"].as_str().ok_or_else(|| Error::Invalid("no course".into()))?;
///         Ok(Self { course: course.to_owned() })
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be kept in Lamport's inbox",
    label = "not `lamport::Command`",
    note = "add `#[derive(lamport::Command)]` to `{Self}`"
)]
pub trait Command: Decider + Sized {
    /// The fields the inbox keeps apart as personal data, with the keys of their subjects; none
    /// by default.
    ///
    /// A command has no tags, so a field's subject is another of its fields, whose value
    /// identifies the person: [`subjects`](Command::subjects) returns it as a tag, which erasing
    /// matches by key and value, so its key must be the one events tag the person with. `#[derive(Command)]` lists the fields marked `#[personal(subject = "...")]`.
    const PERSONAL: &'static [PersonalField] = &[];

    /// Returns the subjects of the command's personal fields, each as a tag of the subject
    /// field's key and value; none by default.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a subject breaks the rule for tags.
    fn subjects(&self) -> Result<Vec<Tag>> {
        Ok(Vec::new())
    }

    /// Returns the command as the inbox keeps it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the command cannot be written as JSON. The message never
    /// quotes the command's data.
    fn encode(&self) -> Result<Payload>;

    /// Returns the command that `payload` holds, as [`encode`](Command::encode) wrote it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the payload does not fit the command. The message names
    /// where in the payload, never what it holds.
    fn decode(payload: &Payload) -> Result<Self>;
}

/// What submitting a command did: the inbox's identifier for it, and where it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submitted {
    /// The inbox's identifier for the command.
    pub id: CommandId,
    /// Where the command stands: `Pending` when it was just submitted.
    pub status: CommandStatus,
    /// Whether the key was submitted before, so this answer is the earlier submission's.
    pub deduplicated: bool,
}

/// A command claimed from the inbox under a lease, for one attempt to run it.
///
/// Its `(id, claims)` pair fences the attempt: the command is completed only where both still
/// match, so a worker whose lease ran out and whose command another worker claimed again changes
/// nothing, even after a retry has counted the command's attempts from zero again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    /// The inbox's identifier for the command.
    pub id: CommandId,
    /// Who submitted the command, or `None` if it was an anonymous request.
    pub actor: Option<Actor>,
    /// The key the command was submitted under.
    pub key: AppendId,
    /// The command's name, which it is run by.
    pub name: CommandName,
    /// The command's fields.
    pub payload: Payload,
    /// The id of the request the command was submitted in.
    pub correlation: Option<CorrelationId>,
    /// The values that request's log lines carried.
    pub log_context: Map<String, Value>,
    /// The trace the command was submitted in.
    pub trace: Option<TraceContext>,
    /// The attempt this claim is, counting from 1.
    pub attempts: u32,
    /// The command's claims so far, this one included; unlike `attempts`, a retry never resets it.
    pub claims: u32,
}

/// A dead command, as its dead letter records it: the command, its attempts, and its last error.
///
/// A command is dead once its last attempt fails. Its row stays in the inbox, so its idempotency
/// key stays taken, until it is retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadLetter {
    /// The inbox's identifier for the dead command.
    pub command: CommandId,
    /// The command's name.
    pub name: CommandName,
    /// The attempts the command had.
    pub attempts: u32,
    /// The error that ended its last attempt.
    pub error: String,
    /// When its last attempt failed, by Laravel's clock.
    pub failed_at: SystemTime,
}

/// A command in an inbox, as a test sees it: what was submitted and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedCommand {
    /// The inbox's identifier for the command.
    pub id: CommandId,
    /// Who submitted it, or `None` for an anonymous request.
    pub actor: Option<Actor>,
    /// The idempotency key it was submitted under.
    pub key: AppendId,
    /// The command's name.
    pub name: CommandName,
    /// The command's fields.
    pub payload: Payload,
    /// Where the command stands.
    pub status: CommandStatus,
    /// The attempts it had.
    pub attempts: u32,
}

/// How one attempt at a claimed command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attempted<T, E> {
    /// The attempt succeeded, and the command was marked done in the same transaction.
    Done(T),
    /// The attempt failed, and what it wrote was rolled back.
    Failed(E),
    /// The attempt succeeded, but its lease ran out and another worker claimed the command
    /// again, so what it wrote was rolled back for that worker's attempt.
    LeaseLost,
    /// The attempt succeeded, but personal data of the command was erased while it ran, so what it
    /// wrote was rolled back: it can hold that data. This is the key of the erased subject.
    Erased(TagKey),
}

/// How an attempt that did not succeed leaves its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The command refused, for the reason given, and is not run again.
    Rejected(String),
    /// The attempt failed with the error given, and the command runs again after `delay`.
    Retry {
        /// What failed, as the inbox keeps it.
        error: String,
        /// How long the command waits before a worker may claim it again.
        delay: Duration,
    },
    /// The attempt failed with the error given, and the command is not run again: it is marked
    /// dead and gets a dead letter.
    Dead(String),
}
