//! `lamport::submit`: puts a durable command in the application's inbox, once per actor and key.

use std::fmt;
use std::pin::Pin;

use lamport_commands::{Commands, SubmitError};
use lamport_core::{AppendId, Command, Error, NewCommand, Submitted};

use crate::execute::{Running, running};

/// Submits `command` to the inbox of the default context under the idempotency key `key`, when
/// awaited.
///
/// The inbox keeps one command per key. The first submission stores the command as pending, for
/// a worker to run later; a repeat under the same key, such as a client's retry, stores nothing
/// and is answered with the first's identifier and current status,
/// [`deduplicated`](Submitted::deduplicated).
///
/// A key belongs to the [`actor`](crate::actor()) who sends it, so no user is answered from
/// another's command. Anonymous requests share their keys, so ask guests for random ones.
///
/// The command runs as the request that submitted it: its events record the user and the id of
/// the request, and its attempts have the values added with [`laravel::context::add`]. A repeat
/// changes none of them.
///
/// In an HTTP request, the route says who's asking, with the middleware
/// [`Record`](crate::http::Record) or [`Anonymous`](crate::http::Anonymous). On a route with
/// neither, nothing is submitted, as in a job such a request dispatched. A console command, a
/// scheduled task, and a worker are not asked.
///
/// Name another context with [`context`](Submission::context). The command type must be registered
/// with `add_command`, so that a worker can run it.
///
/// `?` turns a [`SubmitError`] into a [`laravel::Error`] with an HTTP status: `422` for an
/// invalid key, one submitted before for another command, or a payload or logged context
/// values over the configured [limit](crate::Limits), and `500` otherwise.
///
/// # Examples
///
/// ```ignore
/// async fn subscribe(Params(course): Params<String>, headers: HeaderMap) -> laravel::Result<StatusCode> {
///     let key = headers["Idempotency-Key"].to_str()?;
///     lamport::submit(Subscribe { course, student: "s1".into() }, key).await?;
///     Ok(StatusCode::ACCEPTED)
/// }
/// ```
pub fn submit<C: Command>(command: C, key: impl Into<String>) -> Submission<C> {
    Submission {
        command,
        key: key.into(),
        context: None,
    }
}

/// A durable command waiting to be submitted: [`submit`] returns it, and awaiting it submits.
#[must_use = "a command is submitted only when awaited"]
pub struct Submission<C> {
    command: C,
    key: String,
    context: Option<String>,
}

impl<C> Submission<C> {
    /// Submits the command to the inbox of the declared context `context`, not the default
    /// one. An undeclared context fails the submission.
    pub fn context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }
}

/// Shows the command's name, never its fields: they may hold personal data.
impl<C: Command> fmt::Debug for Submission<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Submission")
            .field("command", &format_args!("{}", C::NAME))
            .field("key", &self.key)
            .field("context", &self.context)
            .finish()
    }
}

impl<C> IntoFuture for Submission<C>
where
    C: Command + Send + Sync + 'static,
{
    type Output = Result<Submitted, SubmitError>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            crate::http::asked().map_err(SubmitError::Failed)?;
            let Running { context, store, .. } = running(self.context).await.map_err(SubmitError::Failed)?;
            let key = AppendId::new(self.key).map_err(SubmitError::Invalid)?;
            let registered = laravel::container::resolve::<Commands>()
                .await
                .map_err(|error| SubmitError::Failed(Error::Internal(format!("the command registry: {error}"))))?
                .is_durable::<C>();
            if !registered {
                return Err(SubmitError::Failed(Error::Invalid(format!(
                    "the command `{}` is not registered as durable, so no worker could run it: add it with \
                     `app.lamport_commands().add_command::<{}>()`",
                    C::NAME,
                    std::any::type_name::<C>()
                ))));
            }
            let command = NewCommand {
                correlation: crate::actor::correlation(),
                log_context: laravel::context::all(),
                trace: lamport_store::trace::current(),
                ..NewCommand::from_command(&self.command, crate::actor(), key).map_err(SubmitError::Failed)?
            };
            store.submit(&context, &command).await.map_err(|error| match error {
                Error::Invalid(_) => SubmitError::Invalid(error),
                error => SubmitError::Failed(error),
            })
        })
    }
}
