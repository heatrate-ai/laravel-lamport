//! Durable commands as the inbox keeps them: submitted under an idempotency key, run later.

use std::fmt;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::event::category;
use crate::{AppendId, Command, CommandName, Error, Payload, Result};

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

/// A command to submit to the inbox: its idempotency key, its name, and its JSON payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCommand {
    /// The key that names the request; the inbox holds one command per key.
    pub key: AppendId,
    /// The command's name, which the worker runs it by.
    pub name: CommandName,
    /// The command's fields.
    pub payload: Payload,
}

impl NewCommand {
    /// Returns `command` as the inbox keeps it, under `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if the command's name breaks the rule for names, or if the
    /// command does not serialize to JSON.
    pub fn from_command<C: Command + Serialize>(command: &C, key: AppendId) -> Result<Self> {
        let name = CommandName::new(C::NAME)?;
        // The error's text is left out: it may quote the command's data.
        let json = serde_json::to_string(command).map_err(|error| {
            Error::Invalid(format!(
                "the command `{name}` does not serialize to JSON ({})",
                category(&error)
            ))
        })?;
        Ok(Self {
            key,
            name,
            payload: Payload::from_json(json)?,
        })
    }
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
    /// The key the command was submitted under.
    pub key: AppendId,
    /// The command's name, which it is run by.
    pub name: CommandName,
    /// The command's fields.
    pub payload: Payload,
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
