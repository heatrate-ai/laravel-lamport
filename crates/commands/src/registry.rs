//! The registry of an application's commands, filled by providers and the application.

use std::any::{TypeId, type_name};
use std::pin::Pin;

use lamport_core::{Command, ContextName, Error, Payload, Result};
use lamport_store::Store;
use laravel::container::Registrar;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::execute::{CommandError, Executed, execute};

/// What running a durable command returns, its rejection as text.
pub(crate) type Ran<'a> = Pin<Box<dyn Future<Output = Result<Executed, CommandError<String>>> + Send + 'a>>;

/// Runs a durable command from its payload, in a context, with conflict retries.
pub(crate) type Runner = for<'a> fn(&'a Store, &'a ContextName, u32, &'a Payload) -> Ran<'a>;

/// One registered command: its name, its Rust type, and, for a durable one, how to run it.
#[derive(Debug, Clone, Copy)]
struct Registered {
    name: &'static str,
    type_name: &'static str,
    type_id: TypeId,
    runner: Option<Runner>,
}

/// The commands an application runs, by name.
///
/// Service providers and the application add to it while they register, through
/// [`RegistersCommands`]; afterwards it is a service of the application. Each command is known
/// by its [`Command::NAME`], which must be its own: boot fails if two commands share one. A
/// durable command, one submitted to the inbox to run later, is added with
/// [`add_durable`](Self::add_durable), so that a worker can run it from its name and payload.
///
/// # Examples
///
/// ```ignore
/// use lamport::RegistersCommands;
///
/// laravel::Application::configure().with_services(|app| {
///     app.lamport_commands().add::<DefineCourse>().add_durable::<Subscribe>();
/// });
/// ```
#[derive(Debug, Default)]
pub struct Commands {
    registered: Vec<Registered>,
}

impl Commands {
    /// Registers the command `C`. Registering a command again keeps it once.
    pub fn add<C: Command + 'static>(&mut self) -> &mut Self {
        self.register::<C>(None)
    }

    /// Registers the command `C` as durable: `lamport::submit` accepts it, and a worker runs it
    /// from its name and its JSON payload. Registering a command again keeps it once.
    pub fn add_durable<C>(&mut self) -> &mut Self
    where
        C: Command + Serialize + DeserializeOwned + Send + Sync + 'static,
    {
        self.register::<C>(Some(run::<C>))
    }

    /// Registers `C`, keeping a durable runner once either registration gives one.
    fn register<C: Command + 'static>(&mut self, runner: Option<Runner>) -> &mut Self {
        let type_id = TypeId::of::<C>();
        match self
            .registered
            .iter_mut()
            .find(|registered| registered.type_id == type_id)
        {
            Some(registered) => registered.runner = registered.runner.or(runner),
            None => self.registered.push(Registered {
                name: C::NAME,
                type_name: type_name::<C>(),
                type_id,
                runner,
            }),
        }
        self
    }

    /// Returns whether the command type `C` is registered as durable.
    #[must_use]
    pub fn is_durable<C: 'static>(&self) -> bool {
        let type_id = TypeId::of::<C>();
        self.registered
            .iter()
            .any(|registered| registered.type_id == type_id && registered.runner.is_some())
    }

    /// Returns how to run the durable command named `name`, if one is registered.
    pub(crate) fn runner(&self, name: &str) -> Option<Runner> {
        self.registered
            .iter()
            .find(|registered| registered.name == name)
            .and_then(|registered| registered.runner)
    }

    /// Returns the names of the registered commands, in the order they were added.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.registered.iter().map(|registered| registered.name)
    }

    /// Checks that no two commands share a name; the service provider calls it at boot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming the two commands of a name used twice.
    #[doc(hidden)]
    pub fn __check(&self) -> Result<()> {
        for (index, first) in self.registered.iter().enumerate() {
            if let Some(second) = self
                .registered
                .iter()
                .skip(index + 1)
                .find(|other| other.name == first.name)
            {
                return Err(Error::Invalid(format!(
                    "two commands are named `{}`: `{}` and `{}`",
                    first.name, first.type_name, second.type_name
                )));
            }
        }
        Ok(())
    }
}

/// Adds [`lamport_commands`](RegistersCommands::lamport_commands) to Laravel's [`Registrar`].
pub trait RegistersCommands {
    /// Returns the registry of the application's commands, to add to.
    fn lamport_commands(&mut self) -> &mut Commands;
}

impl RegistersCommands for Registrar {
    fn lamport_commands(&mut self) -> &mut Commands {
        self.builder()
    }
}

/// Runs the durable command `C` from its JSON payload.
///
/// The run appends without a receipt: the transaction that marks the command done makes it
/// once, and the command's idempotency key may hold a receipt of another command's run.
fn run<'a, C>(store: &'a Store, context: &'a ContextName, retries: u32, payload: &'a Payload) -> Ran<'a>
where
    C: Command + DeserializeOwned + Send + Sync + 'static,
{
    Box::pin(async move {
        // The error's text is left out: it may quote the payload.
        let command: C = serde_json::from_str(payload.as_json()).map_err(|error| {
            CommandError::Failed(Error::Invalid(format!(
                "the command `{}` does not decode from its payload ({:?} error)",
                C::NAME,
                error.classify()
            )))
        })?;
        execute(store, context, retries, &command, None)
            .await
            .map_err(|error| match error {
                CommandError::Rejected(rejection) => CommandError::Rejected(rejection.to_string()),
                CommandError::Invalid(error) => CommandError::Invalid(error),
                CommandError::Conflict { attempts } => CommandError::Conflict { attempts },
                CommandError::Failed(error) => CommandError::Failed(error),
            })
    })
}
