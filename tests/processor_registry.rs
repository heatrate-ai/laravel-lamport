//! `lamport_processors`: the registry of an application's processors, checked at boot.

use lamport::config::Lamport;
use lamport::{Criterion, LamportServiceProvider, Processor, Processors, RegistersProcessors, StoredEvent};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;

/// Keeps the course roster.
struct CourseRoster;

impl Processor for CourseRoster {
    const NAME: &'static str = "CourseRoster";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![])
    }

    async fn apply(&self, _: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Another processor, in the `billing` context.
struct Ledger;

impl Processor for Ledger {
    const NAME: &'static str = "Ledger";
    const CONTEXT: Option<&'static str> = Some("billing");

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![])
    }

    async fn apply(&self, _: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// A processor taking the roster's name, in another module of the application.
mod reporting {
    use lamport::{Criterion, Processor, StoredEvent};

    pub struct CourseRoster;

    impl Processor for CourseRoster {
        const NAME: &'static str = "CourseRoster";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            Ok(vec![])
        }

        async fn apply(&self, _: &StoredEvent) -> laravel::Result<()> {
            Ok(())
        }

        async fn reset(&self) -> laravel::Result<()> {
            Ok(())
        }
    }
}

/// A processor whose name breaks the rule for names.
struct Unnamed;

impl Processor for Unnamed {
    const NAME: &'static str = "";

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![])
    }

    async fn apply(&self, _: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// A processor that parks by a tag whose key breaks the rule for names.
struct Parking;

impl Processor for Parking {
    const NAME: &'static str = "Parking";
    const PARK_BY: Option<&'static str> = Some("");

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![])
    }

    async fn apply(&self, _: &StoredEvent) -> laravel::Result<()> {
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// Returns a memory-store application with the provider, the `billing` context, and the
/// processors `register` adds.
fn with_processors(register: fn(&mut Processors)) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing");
        })
        .with_services(move |app| register(app.lamport_processors()))
}

/// Returns the message of the error that stops `app` from booting.
async fn boot_error(app: Application) -> String {
    format!("{:#}", app.boot().await.unwrap_err())
}

#[tokio::test]
async fn the_application_lists_its_processors_in_the_order_added_each_once() {
    let app = with_processors(|processors| {
        processors.add(CourseRoster).add(Ledger).add(CourseRoster);
    })
    .create();
    app.boot().await.unwrap();

    let names: Vec<&str> = app.resolve::<Processors>().await.names().collect();

    assert_eq!(names, ["CourseRoster", "Ledger"]);
}

#[tokio::test]
async fn an_application_without_processors_has_an_empty_registry() {
    let app = with_processors(|_| {}).create();
    app.boot().await.unwrap();

    assert_eq!(app.resolve::<Processors>().await.names().count(), 0);
}

#[tokio::test]
async fn boot_refuses_two_processors_with_one_name() {
    let app = with_processors(|processors| {
        processors.add(CourseRoster).add(reporting::CourseRoster);
    })
    .create();

    let message = boot_error(app).await;

    assert!(
        message.contains("two processors are named `CourseRoster`: `")
            && message.contains("processor_registry::CourseRoster")
            && message.contains("processor_registry::reporting::CourseRoster"),
        "{message}"
    );
}

#[tokio::test]
async fn boot_refuses_a_processor_name_that_breaks_the_rule() {
    let app = with_processors(|processors| {
        processors.add(Unnamed);
    })
    .create();

    let message = boot_error(app).await;

    assert!(message.contains("a processor name must not be empty"), "{message}");
}

#[tokio::test]
async fn boot_refuses_a_processor_that_parks_by_a_tag_that_breaks_the_rule() {
    let app = with_processors(|processors| {
        processors.add(Parking);
    })
    .create();

    let message = boot_error(app).await;

    assert!(
        message.contains("the processor `Parking` cannot park by the tag ``: a tag key must not be empty"),
        "{message}"
    );
}

#[tokio::test]
async fn boot_refuses_a_processor_in_a_context_that_is_not_declared() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.lamport_processors().add(Ledger);
        })
        .create();

    let message = boot_error(app).await;

    assert!(
        message.contains("the processor `Ledger` reads the context `billing`, which is not declared"),
        "{message}"
    );
}
