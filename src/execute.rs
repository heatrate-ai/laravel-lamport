//! `lamport::execute`: runs a command in the application, on its store and its config.

use std::fmt;
use std::pin::Pin;

use lamport_commands::{CommandError, Executed};
use lamport_core::{AppendId, Causation, CommandName, ContextName, Decider, Error, Metadata};
use lamport_store::Store;

use crate::config::Lamport;

/// Runs `command` on the application's store, in the default context, when awaited.
///
/// The command reads the events its criteria select, folds them into its state, decides, and
/// appends its events on condition that nothing its criteria select was appended since the
/// read. While the condition fails, the command runs again, up to
/// [`Lamport::conflict_retries`] more times, after a short random wait that grows with each run.
/// Name another context with [`context`](Execution::context), and make the run idempotent with
/// [`idempotency_key`](Execution::idempotency_key).
///
/// Each event records the command's name, and the user and the id of the request. With the feature
/// `opentelemetry`, it also records the trace Laravel exports the run under. A command whose name
/// breaks the rule for names fails.
///
/// In an HTTP request, the route says who's asking, with the middleware
/// [`Record`](crate::http::Record) or [`Anonymous`](crate::http::Anonymous). On a route with
/// neither, the run fails before it reads anything, and so does a run in a job such a request
/// dispatched. A console command, a scheduled task, and a worker are not asked.
///
/// `?` turns a [`CommandError`] into a [`laravel::Error`] with an HTTP status: `422` for a
/// rejection, with the rejection as the message, or for invalid input, such as a tag value with
/// a control character; `409` for a conflict; and `500` otherwise. Awaited outside an
/// application's context, such as in a task spawned with `tokio::spawn`, the run fails.
///
/// # Examples
///
/// ```ignore
/// async fn subscribe(Params(course): Params<String>) -> laravel::Result<StatusCode> {
///     lamport::execute(Subscribe { course, student: "s1".into() }).await?;
///     Ok(StatusCode::CREATED)
/// }
/// ```
pub fn execute<C: Decider>(command: C) -> Execution<C> {
    Execution {
        command,
        context: None,
        key: None,
    }
}

/// A command waiting to run: [`execute`] returns it, and awaiting it runs the command.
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
    /// again. Receipts are kept for at least [`Lamport::receipt_window`], until the daily pruning
    /// after it; then the key runs the command again. A key breaking the rule for names fails the
    /// run as [`CommandError::Invalid`].
    ///
    /// A key belongs to the [`actor`](crate::actor()) who sends it, so no user is answered from
    /// another's run. Anonymous requests share their keys, so ask guests for random ones.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
}

/// Shows the command's name, never its fields: they may hold personal data.
impl<C: Decider> fmt::Debug for Execution<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Execution")
            .field("command", &format_args!("{}", C::NAME))
            .field("context", &self.context)
            .field("key", &self.key)
            .finish()
    }
}

impl<C> IntoFuture for Execution<C>
where
    C: Decider + Send + Sync + 'static,
{
    type Output = Result<Executed, CommandError<C::Rejection>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            crate::http::asked()?;
            let Running { config, context, store } = running(self.context).await?;
            let key = self.key.map(AppendId::new).transpose().map_err(CommandError::Invalid)?;
            let metadata = Metadata {
                actor: crate::actor(),
                correlation: crate::actor::correlation(),
                causation: Some(Causation {
                    command: CommandName::new(C::NAME)?,
                    id: None,
                }),
                trace: None,
            };
            lamport_commands::execute(
                &store,
                &context,
                config.conflict_retries,
                &self.command,
                &metadata,
                key.as_ref(),
            )
            .await
        })
    }
}

/// What running a command in the application needs: Lamport's config, the context, and the
/// store.
pub(crate) struct Running {
    pub(crate) config: Lamport,
    pub(crate) context: ContextName,
    pub(crate) store: Store,
}

/// Returns what running a command in `context`, or the default context, needs.
///
/// # Errors
///
/// Returns [`Error::Unsupported`] outside an application's context, [`Error::Invalid`] without
/// Lamport's config or for an undeclared context, and [`Error::Internal`] if the store cannot be
/// built.
pub(crate) async fn running(context: Option<String>) -> Result<Running, Error> {
    if laravel::context::Context::current().is_none() {
        return Err(Error::Unsupported(
            "a command runs inside an application's context, not in a task spawned outside it".to_owned(),
        ));
    }
    let Some(config) = laravel::config().get::<Lamport>().cloned() else {
        return Err(Error::Invalid(
            "Lamport's config is not set: install LamportServiceProvider".to_owned(),
        ));
    };
    let context = context.unwrap_or_else(|| config.default_context.clone());
    if !config.contexts.contains_key(&context) {
        return Err(Error::Invalid(format!("the context `{context}` is not declared")));
    }
    let context = ContextName::new(context)?;
    let store = laravel::container::resolve::<Store>()
        .await
        .map_err(|error| Error::Internal(format!("the store could not be built: {error}")))?;
    Ok(Running {
        config,
        context,
        store: (*store).clone(),
    })
}
