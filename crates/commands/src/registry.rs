//! The registry of an application's commands, filled by providers and the application.

use std::any::{TypeId, type_name};

use lamport_core::{Command, Error, Result};
use laravel::container::Registrar;

/// One registered command: its name and its Rust type.
#[derive(Debug, Clone, Copy)]
struct Registered {
    name: &'static str,
    type_name: &'static str,
    type_id: TypeId,
}

/// The commands an application runs, by name.
///
/// Service providers and the application add to it while they register, through
/// [`RegistersCommands`]; afterwards it is a service of the application. Each command is known
/// by its [`Command::NAME`], which must be its own: boot fails if two commands share one.
///
/// # Examples
///
/// ```ignore
/// use lamport::RegistersCommands;
///
/// laravel::Application::configure().with_services(|app| {
///     app.lamport_commands().add::<DefineCourse>().add::<Subscribe>();
/// });
/// ```
#[derive(Debug, Default)]
pub struct Commands {
    registered: Vec<Registered>,
}

impl Commands {
    /// Registers the command `C`. Registering a command again keeps it once.
    pub fn add<C: Command + 'static>(&mut self) -> &mut Self {
        let type_id = TypeId::of::<C>();
        if !self.registered.iter().any(|registered| registered.type_id == type_id) {
            self.registered.push(Registered {
                name: C::NAME,
                type_name: type_name::<C>(),
                type_id,
            });
        }
        self
    }

    /// Returns whether the command type `C` is registered.
    #[must_use]
    pub fn contains<C: 'static>(&self) -> bool {
        let type_id = TypeId::of::<C>();
        self.registered.iter().any(|registered| registered.type_id == type_id)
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
