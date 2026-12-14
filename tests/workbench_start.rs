//! The workbench's `start`, on faked processes: what it runs, and in which order.

use laravel::process;
use laravel::testing::prelude::*;

use crate::workbench;

/// Each process has a memory store of its own, so the worker would never see an event.
#[laravel::test(app = in_memory)]
async fn it_refuses_the_memory_store(app: Application) {
    let processes = process::fake();

    app.command("start")
        .await
        .assert_failed()
        .assert_error_output_contains("cargo workbench serve");

    processes.assert_nothing_ran();
}

fn in_memory() -> Application {
    workbench::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .create()
}

/// The container is real: these need Docker, and no server of their own.
mod slow {
    use std::net::TcpStream;

    use laravel::process::{self, ProcessFake};
    use laravel::testing::prelude::*;

    use crate::workbench;

    /// The workbench with a database that isn't there, which `start` must not use.
    fn on_postgres() -> Application {
        workbench::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("LAMPORT_STORE", "postgres")
            .with_env("DATABASE_URL", "postgres://postgres:password@127.0.0.1:1/none")
            .create()
    }

    /// The command lines that ran, with `workbench` for the path of this program.
    fn ran(processes: &ProcessFake) -> Vec<String> {
        let this = std::env::current_exe().unwrap();
        processes
            .ran()
            .iter()
            .map(|process| process.command().replace(this.to_str().unwrap(), "workbench"))
            .collect()
    }

    /// Whether the server that the processes were given still answers.
    fn its_server_answers(processes: &ProcessFake) -> bool {
        let ran = processes.ran();
        let url = ran[0].env("DATABASE_URL").expect("a database of its own");
        assert!(ran.iter().all(|process| process.env("DATABASE_URL") == Some(url)));
        let (_, server) = url.to_str().unwrap().rsplit_once('@').unwrap();
        let (address, _) = server.split_once('/').unwrap();
        TcpStream::connect(address).is_ok()
    }

    /// A faked process ends at once, as a server does whose port is taken.
    #[laravel::test(app = on_postgres)]
    async fn it_migrates_then_serves_and_works_the_queue_until_one_of_them_stops(app: Application) {
        let processes = process::fake();

        app.command("start --port 8123")
            .await
            .assert_failed()
            .assert_error_output_contains("stopped by itself");

        assert_eq!(
            ran(&processes),
            [
                "workbench migrate --force",
                "workbench serve --port 8123",
                "workbench queue:work",
            ]
        );
        assert!(!its_server_answers(&processes), "the container outlived `start`");
    }

    #[laravel::test(app = on_postgres)]
    async fn it_removes_the_container_when_the_migrations_fail(app: Application) {
        let processes = process::fake().with("* migrate --force", process::result().exit_code(1));

        app.command("start").await.assert_failed();

        assert_eq!(ran(&processes), ["workbench migrate --force"]);
        assert!(!its_server_answers(&processes), "the container outlived `start`");
    }
}
