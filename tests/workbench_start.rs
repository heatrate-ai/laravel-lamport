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
    use std::process::Command;
    use std::sync::{Arc, OnceLock};

    use laravel::process::{self, Invocation, ProcessFake};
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

    /// The container that `start` runs, as Docker lists it.
    #[derive(Debug)]
    struct Container {
        id: String,
        /// The addresses its ports are published on.
        ports: String,
    }

    impl Container {
        /// Finds the container whose server `process` was given.
        fn of(process: &Invocation) -> Self {
            let url = process.env("DATABASE_URL").unwrap().to_str().unwrap();
            let (_, server) = url.rsplit_once(':').unwrap();
            let (port, _) = server.split_once('/').unwrap();
            let published = format!(":{port}->5432/tcp");
            let running = docker(&["ps", "--format", "{{.ID}} {{.Ports}}"]);
            let listed = running.lines().find(|container| container.contains(&published));
            let (id, ports) = listed.expect("a container on that port").split_once(' ').unwrap();
            Self {
                id: id.to_owned(),
                ports: ports.to_owned(),
            }
        }

        fn exists(&self) -> bool {
            let id = format!("id={}", self.id);
            !docker(&["ps", "--all", "--quiet", "--filter", &id]).is_empty()
        }
    }

    fn docker(arguments: &[&str]) -> String {
        let output = Command::new("docker").args(arguments).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Fakes every process, and looks up the container when the migrations run, which end with
    /// `exit_code`.
    fn migrating(exit_code: i32) -> (ProcessFake, Arc<OnceLock<Container>>) {
        let container = Arc::new(OnceLock::new());
        let found = Arc::clone(&container);
        let processes = process::fake().with("* migrate --force", move |process: &Invocation| {
            found.set(Container::of(process)).unwrap();
            process::result().exit_code(exit_code)
        });
        (processes, container)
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

    /// A faked process ends at once, as a server does whose port is taken.
    #[laravel::test(app = on_postgres)]
    async fn it_migrates_then_serves_and_works_the_queue_until_one_of_them_stops(app: Application) {
        let (processes, container) = migrating(0);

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
        let databases: Vec<_> = processes
            .ran()
            .iter()
            .map(|process| process.env("DATABASE_URL").map(ToOwned::to_owned))
            .collect();
        assert!(databases.iter().all(|url| url == &databases[0]), "{databases:?}");
        assert!(!container.get().unwrap().exists());
    }

    /// Its password is no secret, so other machines must not reach it.
    #[laravel::test(app = on_postgres)]
    async fn its_server_answers_this_machine_only(app: Application) {
        let (_processes, container) = migrating(0);

        app.command("start").await;

        let ports = &container.get().unwrap().ports;
        assert!(ports.starts_with("127.0.0.1:") && !ports.contains(','), "{ports}");
    }

    #[laravel::test(app = on_postgres)]
    async fn it_removes_the_container_when_the_migrations_fail(app: Application) {
        let (processes, container) = migrating(1);

        app.command("start").await.assert_failed();

        assert_eq!(ran(&processes), ["workbench migrate --force"]);
        assert!(!container.get().unwrap().exists());
    }

    #[laravel::test(app = on_postgres)]
    async fn it_says_why_it_stopped_when_the_container_cannot_be_removed(app: Application) {
        let _processes = process::fake().with("* migrate --force", |process: &Invocation| {
            docker(&["rm", "--force", "--volumes", &Container::of(process).id]);
            process::result().exit_code(1)
        });

        app.command("start")
            .await
            .assert_failed()
            .assert_error_output_contains("failed to remove the PostgreSQL container")
            .assert_error_output_contains("migrate --force");
    }

    /// Closing the terminal sends a hang-up, and the processes `start` runs don't get one.
    #[cfg(unix)]
    #[laravel::test(app = on_postgres)]
    async fn closing_its_terminal_stops_it_as_ctrl_c_does(app: Application) {
        use laravel::console::Signal;

        for signal in [Signal::Interrupt, Signal::Terminate, Signal::Hangup] {
            let processes = process::fake();

            app.command("start").sends_signal(signal).await.assert_successful();

            processes.assert_nothing_ran();
        }
    }
}
