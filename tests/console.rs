//! Running durable commands from the console: `lamport:work`, the tick in queue workers, and the
//! dead letters' commands `lamport:dead-letters` and `lamport:retry`.

use laravel::testing::prelude::*;

use crate::submit::in_memory;

#[laravel::test(app = in_memory)]
async fn lamport_dead_letters_lists_the_memory_stores_too(app: Application) {
    app.command("lamport:dead-letters")
        .await
        .assert_successful()
        .assert_error_output_contains("The context `lamport` has no dead letters.");
}

#[laravel::test(app = in_memory)]
async fn lamport_work_refuses_to_sleep_zero_seconds(app: Application) {
    app.command("lamport:work --sleep 0 --stop-when-empty")
        .await
        .assert_failed()
        .assert_error_output_contains("--sleep must be at least 1 second");
}

mod slow {
    use std::time::SystemTime;

    use lamport::config::Lamport;
    use lamport::{CommandId, CommandName, ContextName, DeadLetter, Store};
    use laravel::console::Signal;
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use crate::submit::slow::on_postgres;
    use crate::submit::{Broken, Refuse, enroll, installed};
    use crate::support::configure;

    /// The test app, with one attempt a command, so a failure makes it dead at once.
    fn one_attempt() -> Application {
        installed(configure())
            .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "1")
            .create()
    }

    /// The test app with a context `archive` too, on a connection the app doesn't have, so its
    /// inbox fails. It sorts first, ahead of the contexts that work.
    fn with_a_failing_context() -> Application {
        installed(configure())
            .with_env("LAMPORT_ARCHIVE_CONNECTION", "nowhere")
            .with_config(|config, env| {
                config.section_mut::<Lamport>().add_context(env, "archive");
            })
            .create()
    }

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn billing() -> ContextName {
        ContextName::new("billing").unwrap()
    }

    /// The command `id` in `table`: status, attempts, whether its lease is released, and when it
    /// is available, as text in UTC.
    async fn row(table: &str, id: CommandId) -> (String, i32, bool, String) {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT status, attempts, locked_until IS NULL, \
                 to_char(available_at AT TIME ZONE 'UTC', 'HH24:MI:SS') FROM {table} WHERE id = {}",
                id.value()
            )))
            .select_one_as::<(String, i32, bool, String)>()
            .await
            .unwrap()
            .unwrap()
    }

    async fn status(table: &str, id: CommandId) -> String {
        row(table, id).await.0
    }

    async fn store(app: &Application) -> Store {
        (*app.resolve::<Store>().await).clone()
    }

    #[laravel::test(app = on_postgres)]
    async fn lamport_work_works_every_context_until_no_command_is_available(app: Application) {
        let ada = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let refused = lamport::submit(Refuse, "req-2").await.unwrap().id;
        let bob = lamport::submit(enroll("bob"), "req-3")
            .context("billing")
            .await
            .unwrap()
            .id;

        let run = app.command("lamport:work --stop-when-empty").await;

        run.assert_successful()
            .assert_output_contains(&format!("lamport #{ada} Enroll, attempt 1: done"))
            .assert_output_contains(&format!(
                "lamport #{refused} Refuse, attempt 1: rejected: the course is full"
            ))
            .assert_output_contains(&format!("billing #{bob} Enroll, attempt 1: done"));
        assert_eq!(
            (
                status("lamport_commands", ada).await,
                status("lamport_commands", refused).await,
                status("billing_commands", bob).await,
            ),
            ("done".to_owned(), "rejected".to_owned(), "done".to_owned())
        );
    }

    #[laravel::test(app = on_postgres)]
    async fn lamport_work_works_only_the_contexts_it_is_given(app: Application) {
        let ada = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let bob = lamport::submit(enroll("bob"), "req-2")
            .context("billing")
            .await
            .unwrap()
            .id;

        app.command("lamport:work --context billing --stop-when-empty")
            .await
            .assert_successful()
            .assert_output_missing("lamport #");

        assert_eq!(
            (
                status("lamport_commands", ada).await,
                status("billing_commands", bob).await
            ),
            ("pending".to_owned(), "done".to_owned())
        );
    }

    #[laravel::test(app = on_postgres)]
    async fn lamport_work_refuses_an_undeclared_context(app: Application) {
        app.command("lamport:work --context shop --stop-when-empty")
            .await
            .assert_failed()
            .assert_error_output_contains("the context `shop` is not declared");
    }

    #[laravel::test(app = on_postgres)]
    async fn lamport_work_waits_for_commands_until_it_is_told_to_stop(app: Application) {
        app.command("lamport:work")
            .sends_signal(Signal::Interrupt)
            .await
            .assert_successful();
    }

    #[laravel::test(app = on_postgres)]
    async fn the_tick_works_every_context(app: Application) {
        let ada = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let bob = lamport::submit(enroll("bob"), "req-2")
            .context("billing")
            .await
            .unwrap()
            .id;

        app.tick("lamport:work").await.unwrap();

        assert_eq!(
            (
                status("lamport_commands", ada).await,
                status("billing_commands", bob).await
            ),
            ("done".to_owned(), "done".to_owned())
        );
    }

    #[laravel::test(app = with_a_failing_context)]
    async fn the_tick_works_the_other_contexts_when_one_fails_then_reports_it(app: Application) {
        let ada = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let bob = lamport::submit(enroll("bob"), "req-2")
            .context("billing")
            .await
            .unwrap()
            .id;

        let ticked = app.tick("lamport:work").await;

        assert!(ticked.is_err(), "the failing context fails the tick");
        assert_eq!(
            (
                status("lamport_commands", ada).await,
                status("billing_commands", bob).await
            ),
            ("done".to_owned(), "done".to_owned())
        );
    }

    #[laravel::test(app = with_a_failing_context)]
    async fn lamport_work_works_the_other_contexts_when_one_fails_then_reports_it(app: Application) {
        let ada = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let bob = lamport::submit(enroll("bob"), "req-2")
            .context("billing")
            .await
            .unwrap()
            .id;

        app.command("lamport:work --stop-when-empty")
            .await
            .assert_exit_code(1)
            .assert_output_contains(&format!("lamport #{ada} Enroll, attempt 1: done"))
            .assert_output_contains(&format!("billing #{bob} Enroll, attempt 1: done"))
            .assert_error_output_contains("archive: ");
    }

    #[laravel::test(app = with_a_failing_context)]
    async fn lamport_work_stops_when_every_context_it_works_fails(app: Application) {
        app.command("lamport:work --context archive")
            .await
            .assert_failed()
            .assert_error_output_contains("archive: ");
    }

    #[laravel::test(app = one_attempt)]
    async fn the_store_lists_a_contexts_dead_letters_by_when_they_failed(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let first = lamport::submit(Broken, "req-1").await.unwrap().id;
        let second = lamport::submit(Broken, "req-2").await.unwrap().id;
        lamport::submit(Broken, "req-3").context("billing").await.unwrap();
        lamport::work().await.unwrap();
        app.travel_to(at("2026-12-14T09:00:07Z"));
        lamport::work().await.unwrap();
        let store = store(&app).await;

        let dead = store.dead_letters(&ContextName::default()).await.unwrap();

        let letter = |command, failed_at: &str| DeadLetter {
            command,
            name: CommandName::new("Broken").unwrap(),
            attempts: 1,
            error: "invalid input: broken criteria".to_owned(),
            failed_at: SystemTime::try_from(at(failed_at)).unwrap(),
        };
        assert_eq!(
            dead,
            [
                letter(first, "2026-12-14T09:00:00Z"),
                letter(second, "2026-12-14T09:00:07Z")
            ]
        );
        assert_eq!(
            store.dead_letters(&billing()).await.unwrap(),
            [],
            "billing's is not run yet"
        );
    }

    #[laravel::test(app = one_attempt)]
    async fn lamport_dead_letters_lists_a_contexts_dead_commands(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Broken, "req-1").context("billing").await.unwrap().id;
        lamport::work().context("billing").await.unwrap();

        app.command("lamport:dead-letters")
            .await
            .assert_successful()
            .assert_error_output_contains("The context `lamport` has no dead letters.");
        app.command("lamport:dead-letters --context billing")
            .await
            .assert_successful()
            .assert_output_contains(&format!("{id}"))
            .assert_output_contains("Broken")
            .assert_output_contains("2026-12-14 09:00:00")
            .assert_output_contains("invalid input: broken criteria");
    }

    #[laravel::test(app = one_attempt)]
    async fn lamport_retry_runs_a_dead_command_again_with_all_its_attempts(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Broken, "req-1").await.unwrap().id;
        lamport::work().await.unwrap();
        app.travel_to(at("2026-12-14T09:05:00Z"));
        let store = store(&app).await;

        app.command(&format!("lamport:retry {id}"))
            .await
            .assert_successful()
            .assert_error_output_contains(&format!("The command {id} will run again."));

        assert_eq!(
            row("lamport_commands", id).await,
            ("pending".to_owned(), 0, true, "09:05:00".to_owned())
        );
        assert_eq!(store.dead_letters(&ContextName::default()).await.unwrap(), []);
        let again = lamport::work().await.unwrap().unwrap();
        assert_eq!(
            (again.id, again.attempts, status("lamport_commands", id).await),
            (id, 1, "dead".to_owned()),
            "it fails again, and dies again with a new dead letter"
        );
        assert_eq!(store.dead_letters(&ContextName::default()).await.unwrap().len(), 1);
    }

    #[laravel::test(app = one_attempt)]
    async fn lamport_retry_takes_a_context(app: Application) {
        let id = lamport::submit(Broken, "req-1").context("billing").await.unwrap().id;
        lamport::work().context("billing").await.unwrap();

        app.command(&format!("lamport:retry {id} --context billing"))
            .await
            .assert_successful();

        assert_eq!(status("billing_commands", id).await, "pending");
    }

    #[laravel::test(app = on_postgres)]
    async fn lamport_retry_leaves_a_command_that_is_not_dead(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        app.travel_to(at("2026-12-14T09:05:00Z"));

        app.command(&format!("lamport:retry {id}"))
            .await
            .assert_exit_code(1)
            .assert_error_output_contains(&format!("The context `lamport` has no dead command {id}."));
        app.command("lamport:retry 999999")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("The context `lamport` has no dead command 999999.");

        assert_eq!(
            row("lamport_commands", id).await,
            ("pending".to_owned(), 0, true, "09:00:00".to_owned())
        );
    }
}
