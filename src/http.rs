//! Middleware for an application's routes.
//!
//! A request that runs or submits a command, or erases a person's data, says who sent it, through
//! one of these on its route: [`Record`] for the user the application's guard found, or
//! [`Anonymous`] where there is no guard. Lamport never authenticates anyone: the guard does, and the middleware reads whom it
//! found.

use std::fmt;
use std::marker::PhantomData;

use lamport_commands::{ACTOR, CORRELATION, RECORDED, REQUEST};
use lamport_core::{Actor, Error};
use laravel::auth::Authenticatable;
use laravel::context::{self, Context};
use laravel::http::{Middleware, Next, Request, Response};
use serde_json::Value;

/// Records who sends each request, as the application's guard for `U` found them.
///
/// Add it to routes after the middleware that authenticates them. Code that handles the request
/// then reads the user's id from [`actor`](crate::actor()), and [`execute`](crate::execute) and
/// [`submit`](crate::submit()) record it. It is the user at the time the middleware runs: logging
/// in or out later in the request does not change it.
///
/// A request in which the guard found no user fails with `500`, since on a route for users that
/// means the middleware runs before the guard, or the route has none. For a route guests may use
/// too, add [`or_anonymous`](Self::or_anonymous); for a route without a guard, use [`Anonymous`].
/// A request also fails with `500` if the guard fails, or if the user's id is not a valid
/// [`Actor`]: taking such a user for a guest would mix their requests with every guest's.
///
/// The id is kept as text, a number as its digits, and without the type of the user. Users of two
/// types with the same id are the same actor, so give such types ids that cannot be equal, such as
/// ULIDs.
///
/// The middleware also keeps the request's `X-Request-Id`. The events of a command that
/// [`execute`](crate::execute) runs record both. They are hidden values of Laravel's context, so
/// log lines do not carry them.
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
///     // Users only.
///     route
///         .middleware((Authenticate::via::<Tokens>(), Record::<Tokens::User>::new()))
///         .group(|route| {
///             route.get("/whoami", whoami);
///         });
///     // Users and guests.
///     route.get("/whoever", whoami).middleware((
///         Authenticate::via::<Tokens>().optional(),
///         Record::<Tokens::User>::new().or_anonymous(),
///     ));
/// }
/// ```
pub struct Record<U> {
    guests: bool,
    user: PhantomData<fn() -> U>,
}

impl<U: Authenticatable> Record<U> {
    /// Returns the middleware for users of type `U`, which fails a request without one.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            guests: false,
            user: PhantomData,
        }
    }

    /// Lets a request without a user through, recorded as anonymous.
    ///
    /// Use it on a route guests may use, after a guard that lets them pass, such as
    /// `Authenticate::via::<Tokens>().optional()`. Guests share their idempotency keys, so have
    /// their clients make up a random key for each request.
    ///
    /// Keep it after the guard. Before the guard, on a route with a session, the middleware finds
    /// no user yet and can't tell that from a guest: it lets a logged-in user through as
    /// anonymous, with no error. Their events then record no actor, and they share their
    /// idempotency keys with every guest. Without this call the same order fails the request.
    #[must_use]
    pub const fn or_anonymous(mut self) -> Self {
        self.guests = true;
        self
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
        write!(f, "Record<{}>", std::any::type_name::<U>())?;
        if self.guests {
            f.write_str(" or anonymous")?;
        }
        Ok(())
    }
}

impl<U: Authenticatable> Middleware for Record<U> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let user = request.user::<U>().await.map_err(|error| {
            error.context(
                "`lamport::http::Record` could not ask the guard who sent the request: add it to the route after \
                 the middleware that authenticates it, such as `Authenticate::via`, or use \
                 `lamport::http::Anonymous` on a route without a guard",
            )
        })?;
        match user {
            Some(user) => context::add_hidden(ACTOR, actor_of(&user)?.as_str()),
            None if self.guests => {}
            None => {
                return Err(laravel::Error::msg(
                    "`lamport::http::Record` found no user: add it to the route after the middleware that \
                     authenticates it, such as `Authenticate::via`, or call `.or_anonymous()` on it if guests may \
                     use the route",
                ));
            }
        }
        record(&request);
        Ok(next.run(request).await)
    }
}

/// Records each request as anonymous, on a route that has no guard.
///
/// Use it where anyone may run a command and nobody is asked who they are, such as a public
/// sign-up. A command the request runs records no actor, even if the request carries a user's
/// credentials. Its requests share their idempotency keys, so have clients make up a random key
/// for each request. The middleware keeps the request's `X-Request-Id`, as [`Record`] does.
///
/// # Examples
///
/// ```
/// use lamport::http::Anonymous;
/// use laravel::routing::Router;
///
/// async fn sign_up() {}
///
/// fn api(route: &mut Router) {
///     route.post("/sign-ups", sign_up).middleware(Anonymous);
/// }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Anonymous;

impl Middleware for Anonymous {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        record(&request);
        Ok(next.run(request).await)
    }
}

/// Marks the request as recorded, and keeps its `X-Request-Id`.
fn record(request: &Request) {
    context::add_hidden(RECORDED, true);
    if let Some(id) = request.id() {
        context::add_hidden(CORRELATION, id);
    }
}

/// Marks every HTTP request, so a command knows when it must have been told who's asking.
///
/// The provider adds it to the application's global middleware.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MarkRequest;

impl Middleware for MarkRequest {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        context::add_hidden(REQUEST, true);
        Ok(next.run(request).await)
    }
}

/// Checks that the code running a command or erasing was told who's asking, if it handles a
/// request.
///
/// A console command, a worker, a scheduled task, and code outside an application are not asked.
/// A queued job answers for the request that dispatched it, whose context values it starts with.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] in a request that none of Lamport's route middleware recorded.
pub(crate) fn asked() -> Result<(), Error> {
    if Context::current().is_none() {
        return Ok(());
    }
    let in_request = context::get_hidden::<bool>(REQUEST).unwrap_or(false);
    let recorded = context::get_hidden::<bool>(RECORDED).unwrap_or(false);
    if in_request && !recorded {
        return Err(Error::Unsupported(
            "no middleware of Lamport's recorded who sent this request, so it runs no command and erases \
             nothing: add \
             `lamport::http::Record::<User>::new()` to the route after the middleware that authenticates it, \
             `.or_anonymous()` on it if guests may use the route, or `lamport::http::Anonymous` if the route has \
             no guard"
                .to_owned(),
        ));
    }
    Ok(())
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
