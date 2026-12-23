//! What a failed attempt leaves: a rejection, a retry after a doubling backoff, or, at the last
//! attempt, a dead command with a dead letter. Time travels; nothing waits.

mod slow {
    use std::time::Duration;

    use lamport::{
        Attempted, CommandError, CommandId, CommandName, CommandStatus, ContextName, Criterion, Decider, Error, Events,
        Failure, Position, RegistersCommands, Store, StoredEvent, Submitted, Worked,
    };
    use laravel::db;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use crate::submit::slow::on_postgres;
    use crate::submit::{Broken, Refuse, enroll, installed};
    use crate::support::configure;

    /// The test app, with three attempts a command.
    fn three_attempts() -> Application {
        installed(configure())
            .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "3")
            .create()
    }

    /// Fails with a NUL in its text, which `PostgreSQL`'s `text` can't hold: as a rejection, or
    /// before it reads.
    #[derive(Debug, lamport::Command)]
    struct Garbled {
        rejects: bool,
    }

    impl Decider for Garbled {
        const NAME: &'static str = "Garbled";
        type State = ();
        type Rejection = String;

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            if self.rejects {
                Ok(Vec::new())
            } else {
                Err(Error::Invalid("broken\0criteria".to_owned()))
            }
        }

        fn evolve(&self, (): (), _: &StoredEvent) -> lamport::Result<()> {
            Ok(())
        }

        fn decide(&self, (): &()) -> Result<Events, String> {
            Err("no\0room".to_owned())
        }
    }

    /// The test app with `Garbled`, and `attempts` attempts a command.
    fn garbling(attempts: &str) -> Application {
        installed(configure())
            .with_services(|app| {
                app.lamport_commands().add_command::<Garbled>();
            })
            .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", attempts)
            .create()
    }

    fn garbling_five_times() -> Application {
        garbling("5")
    }

    fn garbling_once() -> Application {
        garbling("1")
    }

    /// Works one command, and returns where the attempt left it.
    async fn settled() -> lamport::Result<Option<CommandStatus>> {
        Ok(lamport::work().await?.and_then(|worked| worked.settled))
    }

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    /// The command row: status, attempts, last error, whether its lease is released, and when
    /// it is available, as text in UTC.
    async fn row(id: CommandId) -> (String, i32, Option<String>, bool, String) {
        let id = id.value();
        db::query!(
            "SELECT status, attempts, last_error, locked_until IS NULL, \
             to_char(available_at AT TIME ZONE 'UTC', 'HH24:MI:SS') FROM lamport_commands WHERE id = {id}"
        )
        .select_one_as::<(String, i32, Option<String>, bool, String)>()
        .await
        .unwrap()
        .unwrap()
    }

    /// The dead letters: command, attempts, error, and when it failed, as text in UTC.
    async fn dead_letters() -> Vec<(i64, i32, String, String)> {
        db::query!(
            "SELECT command_id, attempts, error, to_char(failed_at AT TIME ZONE 'UTC', 'HH24:MI:SS') \
             FROM lamport_dead_letters ORDER BY id"
        )
        .select_as::<(i64, i32, String, String)>()
        .await
        .unwrap()
    }

    fn failed(error: CommandError<String>) -> Attempted<lamport::Executed, CommandError<String>> {
        Attempted::Failed(error)
    }

    fn broken() -> CommandError<String> {
        CommandError::Invalid(Error::Invalid("broken criteria".to_owned()))
    }

    #[laravel::test(app = on_postgres)]
    async fn a_rejection_marks_the_command_rejected_and_its_key_stays_answered(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Refuse, "req-1").await.unwrap().id;

        let worked = lamport::work().await.unwrap();

        assert_eq!(
            worked,
            Some(Worked {
                id,
                name: CommandName::new("Refuse").unwrap(),
                attempts: 1,
                outcome: failed(CommandError::Rejected("the course is full".to_owned())),
                settled: Some(CommandStatus::Rejected),
            })
        );
        assert_eq!(
            row(id).await,
            (
                "rejected".to_owned(),
                1,
                Some("the course is full".to_owned()),
                true,
                "09:00:00".to_owned()
            )
        );
        assert_eq!(lamport::work().await, Ok(None), "a rejected command is not run again");
        assert_eq!(
            lamport::submit(Refuse, "req-1").await,
            Ok(Submitted {
                id,
                status: CommandStatus::Rejected,
                deduplicated: true,
            })
        );
    }

    #[laravel::test(app = garbling_five_times)]
    async fn a_rejection_whose_text_holds_a_nul_marks_the_command_rejected(_app: Application) {
        let id = lamport::submit(Garbled { rejects: true }, "req-1").await.unwrap().id;

        let settled = settled().await;

        assert_eq!(settled, Ok(Some(CommandStatus::Rejected)));
        assert_eq!(row(id).await.2, Some("no\u{fffd}room".to_owned()));
    }

    #[laravel::test(app = garbling_five_times)]
    async fn a_failure_whose_text_holds_a_nul_waits_for_its_next_attempt(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Garbled { rejects: false }, "req-1").await.unwrap().id;

        let settled = settled().await;

        assert_eq!(settled, Ok(Some(CommandStatus::Pending)));
        assert_eq!(
            row(id).await,
            (
                "pending".to_owned(),
                1,
                Some("invalid input: broken\u{fffd}criteria".to_owned()),
                true,
                "09:00:10".to_owned()
            )
        );
    }

    #[laravel::test(app = garbling_once)]
    async fn a_last_failure_whose_text_holds_a_nul_leaves_a_dead_letter(_app: Application) {
        let id = lamport::submit(Garbled { rejects: false }, "req-1").await.unwrap().id;

        let settled = settled().await;

        assert_eq!(settled, Ok(Some(CommandStatus::Dead)));
        let letters = dead_letters().await;
        assert_eq!(
            letters
                .iter()
                .map(|letter| (letter.0, letter.2.as_str()))
                .collect::<Vec<_>>(),
            [(id.value(), "invalid input: broken\u{fffd}criteria")]
        );
    }

    #[laravel::test(app = on_postgres)]
    async fn a_failed_attempt_runs_again_after_a_backoff_that_doubles(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Broken, "req-1").await.unwrap().id;
        let error = Some(broken().to_string());

        let first = lamport::work().await.unwrap().unwrap();
        let after_first = row(id).await;
        app.travel_to(at("2026-12-14T09:00:09Z"));
        let too_soon = lamport::work().await.unwrap();
        app.travel_to(at("2026-12-14T09:00:10Z"));
        let second = lamport::work().await.unwrap().unwrap();
        let after_second = row(id).await;
        app.travel_to(at("2026-12-14T09:00:30Z"));
        let third = lamport::work().await.unwrap().unwrap();

        assert_eq!(
            (first.attempts, first.outcome, first.settled),
            (1, failed(broken()), Some(CommandStatus::Pending))
        );
        assert_eq!(
            after_first,
            ("pending".to_owned(), 1, error.clone(), true, "09:00:10".to_owned())
        );
        assert_eq!(too_soon, None);
        assert_eq!((second.attempts, second.settled), (2, Some(CommandStatus::Pending)));
        assert_eq!(
            after_second,
            ("pending".to_owned(), 2, error.clone(), true, "09:00:30".to_owned())
        );
        assert_eq!((third.attempts, third.settled), (3, Some(CommandStatus::Pending)));
        assert_eq!(
            row(id).await,
            ("pending".to_owned(), 3, error, true, "09:01:10".to_owned())
        );
    }

    #[laravel::test(app = three_attempts)]
    async fn a_failure_on_the_last_attempt_makes_the_command_dead_with_a_dead_letter(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(Broken, "req-1").await.unwrap().id;
        lamport::work().await.unwrap().unwrap();
        app.travel_to(at("2026-12-14T09:00:10Z"));
        lamport::work().await.unwrap().unwrap();
        app.travel_to(at("2026-12-14T09:00:30Z"));

        let last = lamport::work().await.unwrap().unwrap();

        assert_eq!(
            (last.attempts, last.outcome, last.settled),
            (3, failed(broken()), Some(CommandStatus::Dead))
        );
        let error = broken().to_string();
        assert_eq!(
            row(id).await,
            ("dead".to_owned(), 3, Some(error.clone()), true, "09:00:30".to_owned())
        );
        assert_eq!(dead_letters().await, [(id.value(), 3, error, "09:00:30".to_owned())]);
        app.travel_to(at("2026-12-15T09:00:00Z"));
        assert_eq!(lamport::work().await, Ok(None), "a dead command is not run again");
        assert_eq!(
            lamport::submit(Broken, "req-1").await,
            Ok(Submitted {
                id,
                status: CommandStatus::Dead,
                deduplicated: true,
            }),
            "its key stays taken"
        );
    }

    #[laravel::test(app = three_attempts)]
    async fn a_command_whose_last_attempt_ran_out_of_its_lease_is_made_dead_without_running(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let store = (*app.resolve::<Store>().await).clone();
        // Three workers stop mid-attempt, each leaving the lease to run out.
        for minute in 1..=3 {
            store
                .claim(&ContextName::default(), Duration::from_secs(30))
                .await
                .unwrap()
                .unwrap();
            app.travel_to(at(&format!("2026-12-14T09:0{minute}:00Z")));
        }

        let worked = lamport::work().await.unwrap().unwrap();

        assert_eq!(
            (worked.attempts, worked.outcome, worked.settled),
            (
                4,
                failed(CommandError::Failed(Error::Internal(
                    "the command used its 3 attempts: the last ended with its lease, before it finished".to_owned()
                ))),
                Some(CommandStatus::Dead)
            )
        );
        assert_eq!(row(id).await.0, "dead");
        assert_eq!(dead_letters().await.len(), 1);
        let events = store
            .read(&ContextName::default(), &[], Position::ZERO, None)
            .await
            .unwrap()
            .events;
        assert!(events.is_empty(), "the command did not run: {events:?}");
    }

    #[laravel::test(app = on_postgres)]
    async fn a_worker_whose_lease_was_taken_over_records_no_failure(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = lamport::submit(enroll("ada"), "req-1").await.unwrap().id;
        let store = (*app.resolve::<Store>().await).clone();
        let stale = store
            .claim(&ContextName::default(), Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        app.travel_to(at("2026-12-14T09:00:30Z"));
        lamport::work().await.unwrap().unwrap();

        let recorded = store
            .fail(
                &ContextName::default(),
                &stale,
                &Failure::Retry {
                    error: "too late".to_owned(),
                    delay: Duration::from_secs(10),
                },
            )
            .await
            .unwrap();

        assert!(!recorded);
        assert_eq!(row(id).await, ("done".to_owned(), 2, None, true, "09:00:00".to_owned()));
    }
}
