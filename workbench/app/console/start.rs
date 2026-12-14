//! `start`: everything the workbench needs, from one command.

use std::io::{self, Write};
use std::time::Duration;

use lamport::config::{Lamport, StoreKind};
use laravel::console::{Console, command};
use laravel::prelude::*;
use laravel::process::{Output, Process, RunningProcess};
use laravel::task;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, GenericImage, ImageExt};

/// Start a PostgreSQL in Docker, migrate it, then serve and work the queue until Ctrl+C.
///
/// The server is a new one each time, on a free port, and it is removed with its data at the end.
/// `DATABASE_URL` is not used: to keep the data, run `migrate`, `serve`, and `queue:work` on a
/// server of your own.
#[command("start", long_running)]
pub async fn start(
    /// The port to serve on, instead of 8000.
    #[arg(long)]
    port: Option<u16>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let memory = laravel::config()
        .get::<Lamport>()
        .is_some_and(|config| config.store == StoreKind::Memory);
    if memory {
        console.error(
            "The memory store keeps its events in one process, so a queue worker would never see \
             them. Run `cargo workbench serve` instead.",
        );
        return Ok(1);
    }
    let shutdown = console.trap_shutdown()?;

    console.step("Starting PostgreSQL in Docker; the first time, this downloads its image...");
    let container = task::select! {
        started = postgres() => started?,
        () = shutdown.wait() => return Ok(0),
    };
    let ended = task::select! {
        ended = run(&container, port, console) => ended,
        // This drops `run`, which ends its processes.
        () = shutdown.wait() => Ok(0),
    };
    container
        .rm()
        .await
        .context("failed to remove the PostgreSQL container")?;
    ended
}

/// Starts a PostgreSQL server, the version of `compose.yaml`, and waits until it is ready.
async fn postgres() -> laravel::Result<ContainerAsync<GenericImage>> {
    // The image starts a server to set itself up, which logs to stdout, then the one that stays,
    // which logs to stderr.
    let ready = WaitFor::message_on_stderr("database system is ready to accept connections");
    GenericImage::new("postgres", "19-alpine")
        .with_exposed_port(5432.tcp())
        .with_wait_for(ready)
        .with_env_var("POSTGRES_PASSWORD", "password")
        .with_env_var("POSTGRES_DB", "lamport_workbench")
        .with_startup_timeout(Duration::from_secs(60))
        .start()
        .await
        .context("failed to start PostgreSQL; is Docker running?")
}

/// Migrates the container's database, then serves and works the queue until either stops.
async fn run(
    container: &ContainerAsync<GenericImage>,
    port: Option<u16>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let host = container.get_host().await?;
    let database = container.get_host_port_ipv4(5432).await?;
    let url = format!("postgres://postgres:password@{host}:{database}/lamport_workbench");
    console.info(format!("For the other commands: export DATABASE_URL={url}"));

    workbench(&url, ["migrate", "--force"])?
        .on_output(show)
        .run()
        .await?
        .ensure_successful()?;

    let port = port.map(|port| port.to_string());
    let serve = ["serve"]
        .into_iter()
        .chain(port.iter().flat_map(|port| ["--port", port.as_str()]));
    let mut server = workbench(&url, serve)?.forever().quietly().start()?;
    let mut worker = workbench(&url, ["queue:work"])?.forever().quietly().start()?;
    let ended = task::select! {
        () = follow(&mut server) => "server",
        () = follow(&mut worker) => "queue worker",
    };
    console.error(format!("The {ended} stopped by itself."));
    Ok(1)
}

/// A process that runs one of the workbench's other commands on the database at `url`.
fn workbench<'a>(url: &str, arguments: impl IntoIterator<Item = &'a str>) -> laravel::Result<Process> {
    let program = std::env::current_exe()?.to_string_lossy().into_owned();
    let command = std::iter::once(program).chain(arguments.into_iter().map(str::to_owned));
    Ok(Process::new(command).env("DATABASE_URL", url))
}

/// Shows what a process writes until it ends.
async fn follow(process: &mut RunningProcess) {
    process
        .wait_until(|output| {
            show(output);
            false
        })
        .await;
}

/// Passes a process's output on as it arrives.
fn show(output: &Output) {
    // A closed terminal is no reason to stop.
    let _ = io::stderr().write_all(output.bytes());
}
