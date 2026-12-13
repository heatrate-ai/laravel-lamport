//! `lamport::execute`: runs a command in the application, on its store and its config.

use std::pin::Pin;

use lamport_commands::{CommandError, Executed};
use lamport_core::{AppendId, Command, ContextName, Error};
use lamport_store::Store;

use crate::config::Lamport;

/// Runs `command` on the application's store, in the default context, when awaited.
///
/// The command reads the events its criteria select, folds them into its state, decides, and
/// appends its events on condition that nothing its criteria select was appended since the
/// read. While the condition fails, the command runs again, up to
/// [`Lamport::conflict_retries`] more times. Name another context with
/// [`context`](Execution::context), and make the run idempotent with
/// [`idempotency_key`](Execution::idempotency_key).
///
/// `?` turns a [`CommandError`] into a [`laravel::Error`] with an HTTP status: `422` for a
/// rejection, with the rejection as the message, `409` for a conflict, and `500` otherwise.
///
/// # Examples
///
/// ```ignore
/// async fn subscribe(Path(course): Path<String>) -> laravel::Result<StatusCode> {
///     lamport::execute(Subscribe { course, student: "s1".into() }).await?;
///     Ok(StatusCode::CREATED)
/// }
/// ```
pub fn execute<C: Command>(command: C) -> Execution<C> {
    Execution {
        command,
        context: None,
        key: None,
    }
}

/// A command waiting to run: [`execute`] returns it, and awaiting it runs the command.
#[derive(Debug)]
#[must_use = "a command runs only when awaited"]
pub struct Execution<C> {
    command: C,
    context: Option<String>,
    key: Option<String>,
}

impl<C> Execution<C> {
    /// Runs the command in the declared context `context`, not the default one. An undeclared
    /// context fails the run as invalid.
    pub fn context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Runs the command at most once under `key`, while the receipt of its append is kept.
    ///
    /// The key names one request: a run under a key that already ran is answered with the
    /// positions of the first run, [`deduplicated`](Executed::deduplicated), without deciding
    /// again. Receipts are kept for [`Lamport::receipt_window`]; after that, the key runs the
    /// command again.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
}

impl<C> IntoFuture for Execution<C>
where
    C: Command + Send + Sync + 'static,
{
    type Output = Result<Executed, CommandError<C::Rejection>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Some(config) = laravel::config().get::<Lamport>().cloned() else {
                return Err(CommandError::Failed(Error::Invalid(
                    "Lamport's config is not set: install LamportServiceProvider".to_owned(),
                )));
            };
            let context = self.context.unwrap_or(config.default_context);
            if !config.contexts.contains_key(&context) {
                return Err(CommandError::Failed(Error::Invalid(format!(
                    "the context `{context}` is not declared"
                ))));
            }
            let context = ContextName::new(context)?;
            let key = self.key.map(AppendId::new).transpose()?;
            let store = laravel::container::resolve::<Store>().await.map_err(|error| {
                CommandError::Failed(Error::Invalid(format!("the store could not be built: {error}")))
            })?;
            lamport_commands::execute(&store, &context, config.conflict_retries, &self.command, key.as_ref()).await
        })
    }
}
