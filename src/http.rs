//! Middleware for an application's routes.
//!
//! [`Record`] tells Lamport who sent each request. Lamport never authenticates anyone: the
//! application's guard does, and the middleware reads whom it found.

use std::fmt;
use std::marker::PhantomData;

use lamport_commands::{ACTOR, CORRELATION};
use lamport_core::{Actor, Error};
use laravel::auth::Authenticatable;
use laravel::context;
use laravel::http::{Middleware, Next, Request, Response};
use serde_json::Value;

/// Records who sends each request, as the application's guard for `U` found them.
///
/// Add it to routes after the middleware that authenticates them. Code that handles the request
/// then reads the user's id from [`actor`](crate::actor()). It is the user at the time the
/// middleware runs: logging in or out later in the request does not change it.
///
/// The order matters. Before a request guard, such as `Authenticate::via`, the middleware cannot
/// see the user that guard finds. On a route with a session it then looks for a user there, and
/// records a request without one as a guest's, with no error. On a route without a session, every
/// request fails.
///
/// The id is kept as text, a number as its digits, and without the type of the user. Users of two
/// types with the same id are the same actor, so give such types ids that cannot be equal, such as
/// ULIDs.
///
/// The middleware also keeps the request's `X-Request-Id`. The events of a command that
/// [`execute`](crate::execute) runs record both. They are hidden values of Laravel's context, so
/// log lines do not carry them.
///
/// A request fails with `500` if the guard fails, if the route has no guard for `U`, or if the
/// user's id is not a valid [`Actor`]. Taking such a user for a guest would mix their requests
/// with every guest's.
///
/// # Examples
///
/// ```
/// use lamport::http::Record;
/// use laravel::auth::{Authenticate, RequestGuard};
/// use laravel::routing::Router;
///
/// async fn whoami() -> String {
///     lamport::actor().map_or_else(|| "a guest".to_owned(), |actor| actor.to_string())
/// }
///
/// fn api<Tokens: RequestGuard>(route: &mut Router) {
///     route
///         .middleware((Authenticate::via::<Tokens>(), Record::<Tokens::User>::new()))
///         .group(|route| {
///             route.get("/whoami", whoami);
///         });
/// }
/// ```
pub struct Record<U>(PhantomData<fn() -> U>);

impl<U: Authenticatable> Record<U> {
    /// Returns the middleware for users of type `U`.
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<U: Authenticatable> Default for Record<U> {
    fn default() -> Self {
        Self::new()
    }
}

// Derived, these would ask for a `U` that implements them too.
impl<U> Clone for Record<U> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<U> Copy for Record<U> {}

impl<U> fmt::Debug for Record<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Record<{}>", std::any::type_name::<U>())
    }
}

impl<U: Authenticatable> Middleware for Record<U> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if let Some(user) = request.user::<U>().await? {
            context::add_hidden(ACTOR, actor_of(&user)?.as_str());
        }
        if let Some(id) = request.id() {
            context::add_hidden(CORRELATION, id);
        }
        Ok(next.run(request).await)
    }
}

/// Returns `user` as an actor: a text id as it is, and any other id as its JSON.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the id does not serialize or breaks the rule for names.
fn actor_of<U: Authenticatable>(user: &U) -> Result<Actor, Error> {
    let id = serde_json::to_value(user.auth_id())
        .map_err(|error| Error::Invalid(format!("the user's id does not serialize: {error}")))?;
    Actor::new(match id {
        Value::String(id) => id,
        id => id.to_string(),
    })
}
