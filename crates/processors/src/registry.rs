//! The registry of an application's event processors, filled by providers and the application.

use std::any::{TypeId, type_name};
use std::fmt;
use std::pin::Pin;
use std::sync::Arc;

use lamport_core::{Criterion, Error, ProcessorName, Result, StoredEvent, TagKey};
use laravel::container::Registrar;

use crate::Processor;

/// What applying or resetting returns, through a registered processor.
pub(crate) type Run<'a> = Pin<Box<dyn Future<Output = laravel::Result<()>> + Send + 'a>>;

/// A processor of any type, for the registry to hold and the runner to call.
pub(crate) trait Erased: Send + Sync {
    /// Returns the processor's criteria.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Processor::criteria`].
    fn criteria(&self) -> Result<Vec<Criterion>>;
    /// Returns the key of the tag the processor parks by, unchecked.
    fn park_by(&self) -> Option<&'static str>;
    /// Applies `event` to the read model.
    fn apply<'a>(&'a self, event: &'a StoredEvent) -> Run<'a>;
    /// Empties the read model.
    fn reset(&self) -> Run<'_>;
}

impl<P: Processor> Erased for P {
    fn criteria(&self) -> Result<Vec<Criterion>> {
        Processor::criteria(self)
    }

    fn park_by(&self) -> Option<&'static str> {
        P::PARK_BY
    }

    fn apply<'a>(&'a self, event: &'a StoredEvent) -> Run<'a> {
        Box::pin(Processor::apply(self, event))
    }

    fn reset(&self) -> Run<'_> {
        Box::pin(Processor::reset(self))
    }
}

/// One registered processor: its name, context, Rust type, and the processor itself.
#[derive(Clone)]
struct Registered {
    name: &'static str,
    context: Option<&'static str>,
    type_name: &'static str,
    type_id: TypeId,
    processor: Arc<dyn Erased>,
}

/// The event processors an application runs, by name.
///
/// Service providers and the application add to it while they register, through
/// [`RegistersProcessors`]; afterwards it is a service of the application. Each processor is
/// known by its [`Processor::NAME`], which must be its own across every context: boot fails if
/// two processors share one, if a name breaks the rule for names, if a processor reads a context
/// that is not declared, or if it parks by a tag whose key breaks the rule for names.
///
/// # Examples
///
/// ```ignore
/// use lamport::RegistersProcessors;
///
/// laravel::Application::configure().with_services(|app| {
///     app.lamport_processors().add(CourseRoster);
/// });
/// ```
#[derive(Default)]
pub struct Processors {
    registered: Vec<Registered>,
}

impl Processors {
    /// Registers `processor`. Adding a processor of a type already added keeps the first.
    pub fn add<P: Processor>(&mut self, processor: P) -> &mut Self {
        let type_id = TypeId::of::<P>();
        if !self.registered.iter().any(|registered| registered.type_id == type_id) {
            self.registered.push(Registered {
                name: P::NAME,
                context: P::CONTEXT,
                type_name: type_name::<P>(),
                type_id,
                processor: Arc::new(processor),
            });
        }
        self
    }

    /// Returns each registered processor with its name and context, in the order they were added.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&'static str, Option<&'static str>, &dyn Erased)> {
        self.registered
            .iter()
            .map(|registered| (registered.name, registered.context, registered.processor.as_ref()))
    }

    /// Returns the processor named `name`, with its context.
    pub(crate) fn find(&self, name: &str) -> Option<(Option<&'static str>, &dyn Erased)> {
        self.registered
            .iter()
            .find(|registered| registered.name == name)
            .map(|registered| (registered.context, registered.processor.as_ref()))
    }

    /// Returns the names of the registered processors, in the order they were added.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.registered.iter().map(|registered| registered.name)
    }

    /// Checks every processor's name, context, and tag to park by; the service provider calls it at boot.
    ///
    /// `declared` answers whether a context is declared; a processor without a context reads
    /// the default one, which always is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`](lamport_core::Error::Invalid) for a name used twice, naming the
    /// two processors, a name or a tag to park by that breaks the rule for names, or an undeclared
    /// context.
    #[doc(hidden)]
    pub fn __check(&self, declared: impl Fn(&str) -> bool) -> Result<()> {
        for (index, first) in self.registered.iter().enumerate() {
            ProcessorName::new(first.name)?;
            if let Some(second) = self
                .registered
                .iter()
                .skip(index + 1)
                .find(|other| other.name == first.name)
            {
                return Err(Error::Invalid(format!(
                    "two processors are named `{}`: `{}` and `{}`",
                    first.name, first.type_name, second.type_name
                )));
            }
            if let Some(context) = first.context
                && !declared(context)
            {
                return Err(Error::Invalid(format!(
                    "the processor `{}` reads the context `{context}`, which is not declared",
                    first.name
                )));
            }
            if let Some(key) = first.processor.park_by()
                && let Err(Error::Invalid(why)) = TagKey::new(key)
            {
                return Err(Error::Invalid(format!(
                    "the processor `{}` cannot park by the tag `{key}`: {why}",
                    first.name
                )));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Processors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(
                self.registered
                    .iter()
                    .map(|registered| (registered.name, registered.context, registered.type_name)),
            )
            .finish()
    }
}

/// Adds [`lamport_processors`](RegistersProcessors::lamport_processors) to Laravel's
/// [`Registrar`].
pub trait RegistersProcessors {
    /// Returns the registry of the application's event processors, to add to.
    fn lamport_processors(&mut self) -> &mut Processors;
}

impl RegistersProcessors for Registrar {
    fn lamport_processors(&mut self) -> &mut Processors {
        self.builder()
    }
}
