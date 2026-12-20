//! `lamport::actor`: who the current request was sent by, and the request's id.

use lamport_commands::{ACTOR, CORRELATION};
use lamport_core::{Actor, CorrelationId};
use laravel::context::{self, Context};

/// Returns the user who sent the current request, or `None` if it is anonymous.
///
/// The middleware [`Record`](crate::http::Record) finds the user, so a guest's request is
/// anonymous, and so are a request to a route without the middleware, a console command, and code
/// outside an application. A queued job has the actor of the request that dispatched it, and a
/// durable command that of the request that submitted it.
///
/// The actor is for the record, not for decisions: a command that decides on who is asking takes
/// them as a field of its own type.
///
/// # Examples
///
/// ```
/// assert_eq!(lamport::actor(), None, "outside an application");
/// ```
#[must_use]
pub fn actor() -> Option<Actor> {
    Context::current()?;
    Actor::new(context::get_hidden::<String>(ACTOR)?).ok()
}

/// Returns the id of the current request, a guest's too, or `None` if
/// [`Record`](crate::http::Record) kept none.
pub(crate) fn correlation() -> Option<CorrelationId> {
    Context::current()?;
    CorrelationId::new(context::get_hidden::<String>(CORRELATION)?).ok()
}
