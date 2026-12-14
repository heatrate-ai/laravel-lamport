//! Runs the workbench: `cargo workbench serve`, or any other console command.

use std::process::ExitCode;

#[path = "app/mod.rs"]
mod workbench;

/// The settings the workbench runs under, so that a fresh clone needs no `.env`.
///
/// A variable set in the process's environment wins, as in
/// `LAMPORT_STORE=memory cargo workbench serve`.
const SETTINGS: [(&str, &str); 4] = [
    ("APP_ENV", "local"),
    ("APP_DEBUG", "true"),
    // The server of `compose.yaml`, with a database apart from the tests' `lamport_test`.
    (
        "DATABASE_URL",
        "postgres://postgres:password@127.0.0.1:5433/lamport_workbench",
    ),
    // The workbench has no cache table.
    ("CACHE_STORE", "memory"),
];

fn main() -> ExitCode {
    let unset = SETTINGS.into_iter().filter(|(key, _)| std::env::var_os(key).is_none());
    workbench::configure().with_envs(unset).run()
}
