//! A context's inbox of durable commands, kept in memory: the PostgreSQL inbox's rules, with
//! the time passed in, since `crates/core` has no clock.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::inbox::{Claimed, CommandId, CommandStatus, DeadLetter, Failure, NewCommand, Submitted, SubmittedCommand};
use crate::memory::Split;
use crate::{Actor, AppendId, CommandName, CorrelationId, Error, Payload, Result, Tag, TraceContext};

/// One command in the inbox.
#[derive(Debug)]
struct Row {
    id: CommandId,
    actor: Option<Actor>,
    key: AppendId,
    name: CommandName,
    /// The command's payload, kept apart from its personal data.
    data: Split,
    correlation: Option<CorrelationId>,
    log_context: Map<String, Value>,
    trace: Option<TraceContext>,
    status: CommandStatus,
    attempts: u32,
    /// Every claim of the command, which a retry never resets; claims are fenced on it.
    claims: u32,
    available_at: SystemTime,
    locked_until: Option<SystemTime>,
}

impl Row {
    /// Returns whether the row is still the command `claimed` claimed: same claim, pending.
    fn claimed_by(&self, claimed: &Claimed) -> bool {
        self.id == claimed.id && self.claims == claimed.claims && self.status == CommandStatus::Pending
    }
}

/// A context's inbox: its commands, by id, and its dead letters.
#[derive(Debug, Default)]
pub(crate) struct Inbox {
    /// The commands; each one's id is its index plus one.
    commands: Vec<Row>,
    dead_letters: Vec<DeadLetter>,
}

impl Inbox {
    /// Submits `command` once per actor and idempotency key, available at `now`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if its actor submitted the key before for another command.
    pub(crate) fn submit(&mut self, command: &NewCommand, now: SystemTime) -> Result<Submitted> {
        let earlier = self
            .commands
            .iter()
            .find(|row| row.actor == command.actor && row.key == command.key);
        if let Some(earlier) = earlier {
            if earlier.name != command.name
                || !same_json(&earlier.data.payload, &command.payload)
                || !earlier.data.holds(&command.personal)
            {
                return Err(Error::Invalid(format!(
                    "the idempotency key {} was submitted before for another command",
                    command.key
                )));
            }
            return Ok(Submitted {
                id: earlier.id,
                status: earlier.status,
                deduplicated: true,
            });
        }
        let id = CommandId::new(i64::try_from(self.commands.len()).unwrap_or(i64::MAX).saturating_add(1));
        self.commands.push(Row {
            id,
            actor: command.actor.clone(),
            key: command.key.clone(),
            name: command.name.clone(),
            data: Split::new(command.payload.clone(), command.personal.clone()),
            correlation: command.correlation.clone(),
            log_context: command.log_context.clone(),
            trace: command.trace.clone(),
            status: CommandStatus::Pending,
            attempts: 0,
            claims: 0,
            available_at: now,
            locked_until: None,
        });
        Ok(Submitted {
            id,
            status: CommandStatus::Pending,
            deduplicated: false,
        })
    }

    /// Claims the pending command available longest at `now` whose lease is unset or over,
    /// counts the attempt, and holds it for `lease`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] for a lease of zero, or one reaching past the latest time.
    pub(crate) fn claim(&mut self, lease: Duration, now: SystemTime) -> Result<Option<Claimed>> {
        if lease.is_zero() {
            return Err(Error::Invalid("a command's lease must be longer than zero".to_owned()));
        }
        let until = now
            .checked_add(lease)
            .ok_or_else(|| Error::Invalid("a command's lease is too long".to_owned()))?;
        let Some(row) = self
            .commands
            .iter_mut()
            .filter(|row| {
                row.status == CommandStatus::Pending
                    && row.available_at <= now
                    && row.locked_until.is_none_or(|locked| locked <= now)
            })
            .min_by_key(|row| (row.available_at, row.id))
        else {
            return Ok(None);
        };
        row.attempts = row.attempts.saturating_add(1);
        row.claims = row.claims.saturating_add(1);
        row.locked_until = Some(until);
        Ok(Some(Claimed {
            id: row.id,
            actor: row.actor.clone(),
            key: row.key.clone(),
            name: row.name.clone(),
            payload: row.data.merged()?,
            correlation: row.correlation.clone(),
            log_context: row.log_context.clone(),
            trace: row.trace.clone(),
            attempts: row.attempts,
            claims: row.claims,
        }))
    }

    /// Marks `claimed` done and returns `true`, if the claim still holds.
    pub(crate) fn done(&mut self, claimed: &Claimed) -> bool {
        let Some(row) = self.claimed(claimed) else {
            return false;
        };
        row.status = CommandStatus::Done;
        row.locked_until = None;
        true
    }

    /// Records how a failed attempt at `claimed` leaves it, at `now`, and returns whether the
    /// claim still held.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a retry's delay reaches past the latest time.
    pub(crate) fn fail(&mut self, claimed: &Claimed, failure: &Failure, now: SystemTime) -> Result<bool> {
        let Some(row) = self.claimed(claimed) else {
            return Ok(false);
        };
        match failure {
            Failure::Rejected(_) => row.status = CommandStatus::Rejected,
            Failure::Retry { delay, .. } => {
                row.available_at = now
                    .checked_add(*delay)
                    .ok_or_else(|| Error::Invalid("a command's backoff is too long".to_owned()))?;
            }
            Failure::Dead(error) => {
                row.status = CommandStatus::Dead;
                let letter = DeadLetter {
                    command: row.id,
                    name: row.name.clone(),
                    attempts: row.attempts,
                    error: error.clone(),
                    failed_at: now,
                };
                row.locked_until = None;
                self.dead_letters.push(letter);
                return Ok(true);
            }
        }
        row.locked_until = None;
        Ok(true)
    }

    /// Returns how many commands are pending, whether they can run now or not.
    pub(crate) fn depth(&self) -> u64 {
        self.commands
            .iter()
            .filter(|row| row.status == CommandStatus::Pending)
            .fold(0, |count, _| count.saturating_add(1))
    }

    /// Returns the dead letters, the earliest failure first.
    pub(crate) fn dead_letters(&self) -> Vec<DeadLetter> {
        let mut letters = self.dead_letters.clone();
        letters.sort_by_key(|letter| (letter.failed_at, letter.command));
        letters
    }

    /// Makes the dead command `id` pending at `now` with no attempts, removes its dead letter,
    /// and returns whether it was dead.
    pub(crate) fn retry(&mut self, id: CommandId, now: SystemTime) -> bool {
        let Some(row) = self
            .commands
            .iter_mut()
            .find(|row| row.id == id && row.status == CommandStatus::Dead)
        else {
            return false;
        };
        row.status = CommandStatus::Pending;
        row.attempts = 0;
        row.available_at = now;
        row.locked_until = None;
        self.dead_letters.retain(|letter| letter.command != id);
        true
    }

    /// Returns every command, in the order submitted.
    pub(crate) fn submitted(&self) -> Vec<SubmittedCommand> {
        self.commands
            .iter()
            .map(|row| SubmittedCommand {
                id: row.id,
                actor: row.actor.clone(),
                key: row.key.clone(),
                name: row.name.clone(),
                // A test reads the command as submitted; its stored data always merges.
                payload: row.data.merged().unwrap_or_else(|_| row.data.payload.clone()),
                status: row.status,
                attempts: row.attempts,
            })
            .collect()
    }

    /// Erases the personal data of `subject` in every command, and returns how many had some.
    pub(crate) fn erase(&mut self, subject: &Tag) -> u64 {
        let erased = self
            .commands
            .iter_mut()
            .map(|row| row.data.erase(subject))
            .filter(|erased| *erased)
            .count();
        u64::try_from(erased).unwrap_or(u64::MAX)
    }

    /// Returns the subjects erased from the command `claimed` claimed.
    pub(crate) fn erased(&self, claimed: &Claimed) -> Vec<Tag> {
        let row = self.commands.iter().find(|row| row.id == claimed.id);
        row.map(|row| row.data.erased().to_vec()).unwrap_or_default()
    }

    fn claimed(&mut self, claimed: &Claimed) -> Option<&mut Row> {
        self.commands.iter_mut().find(|row| row.claimed_by(claimed))
    }
}

/// Returns whether two payloads hold the same JSON value, whatever the order of their keys, as
/// PostgreSQL's `jsonb` compares them.
fn same_json(first: &Payload, second: &Payload) -> bool {
    let value = |payload: &Payload| serde_json::from_str::<serde_json::Value>(payload.as_json()).ok();
    match (value(first), value(second)) {
        (Some(first), Some(second)) => first == second,
        _ => first == second,
    }
}
