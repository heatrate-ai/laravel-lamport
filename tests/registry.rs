//! The command registry: what providers and the application register, and names used twice.

use lamport::{Commands, Criterion, Decider, Events, LamportServiceProvider, RegistersCommands, StoredEvent};
use laravel::container::Registrar;
use laravel::testing::prelude::*;

use crate::courses::{Refused, Subscribe};

/// Defines a course; the registry only needs its name.
struct DefineCourse;

/// Another command named `Subscribe`.
struct Impostor;

macro_rules! deciding_nothing {
    ($command:ty, $name:literal) => {
        impl Decider for $command {
            const NAME: &'static str = $name;
            type State = ();
            type Rejection = Refused;

            fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
                Ok(Vec::new())
            }

            fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
                Ok(())
            }

            fn decide(&self, (): &()) -> Result<Events, Refused> {
                Ok(Events::none())
            }
        }
    };
}

deciding_nothing!(DefineCourse, "DefineCourse");
deciding_nothing!(Impostor, "Subscribe");

/// A package that registers its commands from its provider.
struct CoursesServiceProvider;

impl laravel::foundation::ServiceProvider for CoursesServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.lamport_commands().add::<DefineCourse>();
    }
}

/// Returns an application keeping events in memory, whose services `register` adds.
fn with_commands(register: impl FnOnce(&mut Registrar) + 'static) -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
            providers.add(CoursesServiceProvider);
        })
        .with_env("LAMPORT_STORE", "memory")
        .with_services(register)
        .create()
}

async fn names(app: &Application) -> Vec<&'static str> {
    app.resolve::<Commands>().await.names().collect()
}

#[tokio::test]
async fn providers_and_the_application_register_commands_in_order() {
    let app = with_commands(|app| {
        app.lamport_commands().add::<Subscribe>();
    });
    app.boot().await.unwrap();

    assert_eq!(names(&app).await, ["DefineCourse", "Subscribe"]);
}

#[tokio::test]
async fn a_command_registered_twice_is_kept_once() {
    let app = with_commands(|app| {
        app.lamport_commands()
            .add::<DefineCourse>()
            .add::<Subscribe>()
            .add::<Subscribe>();
    });
    app.boot().await.unwrap();

    assert_eq!(names(&app).await, ["DefineCourse", "Subscribe"]);
}

#[tokio::test]
async fn an_application_without_commands_has_an_empty_registry() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_env("LAMPORT_STORE", "memory")
        .create();
    app.boot().await.unwrap();

    assert_eq!(names(&app).await, Vec::<&str>::new());
}

#[tokio::test]
async fn boot_refuses_two_commands_with_one_name() {
    let app = with_commands(|app| {
        app.lamport_commands().add::<Subscribe>().add::<Impostor>();
    });

    let message = format!("{:#}", app.boot().await.unwrap_err());

    assert!(
        message.contains(
            "two commands are named `Subscribe`: `commands::courses::Subscribe` and `commands::registry::Impostor`"
        ),
        "{message}"
    );
}
