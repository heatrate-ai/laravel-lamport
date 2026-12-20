//! The workbench: the smallest application that uses Lamport, for the package's own checks.
//!
//! `cargo workbench serve` serves it, and the suite `workbench` tests it over HTTP. Both declare
//! this module as `workbench` at their crate root, so its paths start with `crate::workbench`.

use lamport::{LamportServiceProvider, RegistersCommands, RegistersProcessors};
use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use crate::workbench::auth::Tokens;
use crate::workbench::commands::{DefineCourse, Subscribe};
use crate::workbench::processors::CourseRoster;

pub mod auth;
pub mod commands;
pub mod console;
pub mod events;
pub mod http;
pub mod processors;
pub mod routes;

laravel::db::migrations!(fn migrations = "workbench/database/migrations");

/// Returns the workbench's application, without the settings it runs under.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        })
        .with_services(|app| {
            app.instance(Tokens);
            app.lamport_commands().add::<DefineCourse>().add_command::<Subscribe>();
            app.lamport_processors().add(CourseRoster);
        })
        .with_commands(|commands, _| {
            commands.discover(env!("CARGO_CRATE_NAME"));
        })
        .with_migrations(migrations())
        .with_routing(|routing, _| {
            routing.api(routes::api).health("/up");
        })
}
