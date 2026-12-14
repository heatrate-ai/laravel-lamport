//! The workbench: the smallest application that uses Lamport, for the package's own checks.
//!
//! `cargo workbench serve` serves it, and the suite `workbench` tests it over HTTP. Both declare
//! this module as `workbench` at their crate root, so its paths start with `crate::workbench`.

use lamport::LamportServiceProvider;
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

laravel::db::migrations!(fn migrations = "workbench/database/migrations");

/// Returns the workbench's application, without the settings it runs under.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_migrations(migrations())
        .with_routing(|routing, _| {
            routing.health("/up");
        })
}
