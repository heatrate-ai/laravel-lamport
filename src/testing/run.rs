//! `app.lamport_command(..)`: running one command in a test, and checking how it ended.

use std::fmt;
use std::pin::Pin;

use lamport_commands::{CommandError, Executed};
use lamport_core::Decider;
use laravel::Application;

use crate::execute::Execution;

/// Runs a Lamport command in a test, as [`lamport::execute`](crate::execute) does in the
/// application.
pub trait RunsCommands {
    /// Prepares a run of `command`; await it to run the command and get its result.
    fn lamport_command<C: Decider>(&self, command: C) -> TestCommandRun<C>;
}

impl RunsCommands for Application {
    fn lamport_command<C: Decider>(&self, command: C) -> TestCommandRun<C> {
        TestCommandRun {
            application: self.clone(),
            execution: crate::execute(command),
        }
    }
}

/// A run of one command, from [`RunsCommands::lamport_command`].
///
/// Await it to run the command in a fresh context of the application, and check how it ended
/// on the [`CommandRunResult`]. A command that fails doesn't fail the test by itself.
#[must_use = "a test command run does nothing unless awaited"]
pub struct TestCommandRun<C> {
    application: Application,
    execution: Execution<C>,
}

impl<C: Decider> fmt::Debug for TestCommandRun<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestCommandRun")
            .field("application", &self.application)
            .field("execution", &self.execution)
            .finish()
    }
}

impl<C> TestCommandRun<C> {
    /// Runs the command in the declared context `context`, not the default one.
    pub fn context(mut self, context: impl Into<String>) -> Self {
        self.execution = self.execution.context(context);
        self
    }

    /// Runs the command under the idempotency key `key`.
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.execution = self.execution.idempotency_key(key);
        self
    }
}

impl<C> IntoFuture for TestCommandRun<C>
where
    C: Decider + Send + Sync + 'static,
{
    type Output = CommandRunResult<C>;
    type IntoFuture = Pin<Box<dyn Future<Output = CommandRunResult<C>> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        let Self { application, execution } = self;
        Box::pin(async move {
            let result = application.scope(async move || execution.await).await;
            CommandRunResult { result }
        })
    }
}

/// How a command run in a test ended, from awaiting a [`TestCommandRun`].
#[derive(Debug)]
pub struct CommandRunResult<C: Decider> {
    result: Result<Executed, CommandError<C::Rejection>>,
}

impl<C: Decider> CommandRunResult<C> {
    /// Returns how the run ended, for checks the assertions do not make.
    pub fn result(&self) -> &Result<Executed, CommandError<C::Rejection>> {
        &self.result
    }

    /// Describes how the run ended, for failure messages.
    fn ended(&self) -> String {
        match &self.result {
            Ok(executed) if executed.deduplicated => {
                "was answered from an earlier run under its idempotency key".to_owned()
            }
            Ok(_) => "succeeded".to_owned(),
            Err(CommandError::Rejected(rejection)) => format!("was rejected ({rejection})"),
            Err(CommandError::Conflict { attempts }) => format!("conflicted on each of its {attempts} runs"),
            Err(CommandError::Invalid(error)) => format!("was invalid ({error})"),
            Err(CommandError::Failed(error)) => format!("failed ({error})"),
        }
    }

    /// Checks that the command ran and appended what it decided.
    ///
    /// # Panics
    ///
    /// Panics if the command was rejected, conflicted, or failed, or if the run was answered
    /// from an earlier run under its idempotency key.
    #[track_caller]
    pub fn assert_succeeded(&self) -> &Self {
        assert!(
            matches!(&self.result, Ok(executed) if !executed.deduplicated),
            "`{}` {}, expected it to succeed",
            C::NAME,
            self.ended()
        );
        self
    }

    /// Checks that the command was rejected with `expected`.
    ///
    /// # Panics
    ///
    /// Panics if the command ended otherwise, or was rejected for another reason.
    #[track_caller]
    pub fn assert_rejected(&self, expected: &C::Rejection) -> &Self
    where
        C::Rejection: PartialEq,
    {
        assert!(
            matches!(&self.result, Err(CommandError::Rejected(rejection)) if rejection == expected),
            "`{}` {}, expected it to be rejected ({expected})",
            C::NAME,
            self.ended()
        );
        self
    }

    /// Checks that the run was answered from an earlier run under its idempotency key.
    ///
    /// # Panics
    ///
    /// Panics if the command ran, or ended otherwise.
    #[track_caller]
    pub fn assert_deduplicated(&self) -> &Self {
        assert!(
            matches!(&self.result, Ok(executed) if executed.deduplicated),
            "`{}` {}, expected it to be answered from an earlier run under its idempotency key",
            C::NAME,
            self.ended()
        );
        self
    }
}

/// Awaits `runs` together in this task, and returns their outputs in order.
///
/// The runs interleave at each await, so a run's condition fails when another appended between
/// its read and its append, as with racing requests. Use it to check that a command keeps its
/// rule when runs race.
///
/// On a test database from `refresh_database`, every run shares the test's one connection and
/// its transaction, so the runs never wait on each other's locks in `PostgreSQL`. To race at the
/// database, give the test an application whose Lamport context is on a connection that commits,
/// without `refresh_database`.
///
/// # Examples
///
/// ```ignore
/// let [first, second] = concurrently([
///     app.lamport_command(subscribe("s1")),
///     app.lamport_command(subscribe("s2")),
/// ])
/// .await
/// .try_into()
/// .unwrap();
/// ```
pub async fn concurrently<I>(runs: I) -> Vec<<I::Item as IntoFuture>::Output>
where
    I: IntoIterator,
    I::Item: IntoFuture,
{
    futures_util::future::join_all(runs.into_iter().map(IntoFuture::into_future)).await
}
