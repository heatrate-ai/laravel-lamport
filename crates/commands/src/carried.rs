//! What a request leaves in Laravel's context for Lamport, and a worker's attempt takes over.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use lamport_core::{Actor, Claimed, CorrelationId};
use laravel::context::{self, Context};
use serde_json::{Map, Value};

/// The hidden context value holding the actor.
///
/// Laravel copies a request's context values into the jobs it dispatches, so renaming a key loses
/// the values of jobs already queued.
pub const ACTOR: &str = "lamport.actor";

/// The hidden context value holding the request's `X-Request-Id`.
pub const CORRELATION: &str = "lamport.correlation";

/// The hidden context value that marks code as running in an HTTP request, or in a job one
/// dispatched.
pub const REQUEST: &str = "lamport.request";

/// The hidden context value that marks a request as recorded: one of Lamport's route middleware
/// said who sent it, or that nobody did.
pub const RECORDED: &str = "lamport.recorded";

/// The values Lamport carries from a request to the worker that runs its durable command.
#[derive(Debug)]
struct Values {
    actor: Option<String>,
    correlation: Option<String>,
    logged: Map<String, Value>,
}

impl Values {
    /// Returns the values of the current context.
    fn current() -> Self {
        Self {
            actor: context::get_hidden(ACTOR),
            correlation: context::get_hidden(CORRELATION),
            logged: context::all(),
        }
    }

    /// Makes these the values of the current context, in place of its own.
    fn replace(&self) {
        for (key, value) in [(ACTOR, &self.actor), (CORRELATION, &self.correlation)] {
            match value {
                Some(value) => context::add_hidden(key, value),
                None => context::forget_hidden(key),
            }
        }
        for key in context::all().keys() {
            context::forget(key);
        }
        for (key, value) in &self.logged {
            context::add(key, value);
        }
    }
}

/// The current context with the values of a claimed command, until it is dropped.
///
/// Dropping it gives the worker its own values back, also when the attempt fails, panics, or is
/// cancelled, so the next command never sees this one's.
// ponytail: swaps the values of the worker's context, since Laravel has no public way to open a
// fresh one. Commands worked at the same time in one context would mix their logged values (their
// events' metadata comes from the inbox); run each in a context of its own once Laravel can.
#[derive(Debug)]
#[must_use = "the worker's own values are back once this is dropped"]
pub(crate) struct Carried {
    own: Values,
}

impl Carried {
    /// Gives the current context the values `claimed` was submitted with.
    ///
    /// Call it inside an application's context.
    pub(crate) fn from(claimed: &Claimed) -> Self {
        let carried = Self { own: Values::current() };
        Values {
            actor: claimed.actor.as_ref().map(Actor::to_string),
            correlation: claimed.correlation.as_ref().map(CorrelationId::to_string),
            logged: claimed.log_context.clone(),
        }
        .replace();
        carried
    }
}

impl Drop for Carried {
    fn drop(&mut self) {
        // Outside the context, reading it would panic, and there is nothing to give back.
        if Context::current().is_some() {
            self.own.replace();
        }
    }
}
