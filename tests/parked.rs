//! `lamport:parked` and `lamport:retry-parked`: the events processors parked because applying them
//! failed, listed without their payloads, and tried again at once; and the queue workers' count of
//! them.

pub(crate) mod slow {
    use lamport::{Append, ContextName, Payload, Store};
    use laravel::db;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use lamport::metrics::PROCESSOR_PARKED_EVENTS;

    use crate::process::slow::{append, read_models, seats};
    use crate::support::{event, recording};

    fn start() -> Timestamp {
        "2026-12-20T09:00:00Z".parse().unwrap()
    }

    /// Parks bob's two enrollments, the first with a payload that must never be printed.
    pub(crate) async fn park_bob(app: &Application) {
        read_models().await;
        app.travel_to(start());
        append(app, "lamport", &[("Enrolled", "ada")]).await;
        let secret = lamport::NewEvent {
            payload: Payload::from_json(r#"{"card":"4111 1111 1111 1111"}"#).unwrap(),
            ..event("Enrolled", &[("student", "bob")])
        };
        app.resolve::<Store>()
            .await
            .append(
                &ContextName::default(),
                &Append {
                    events: vec![secret],
                    ..Append::default()
                },
            )
            .await
            .unwrap();
        append(app, "lamport", &[("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();
    }

    #[laravel::test(app = seats)]
    async fn lamport_parked_lists_each_failed_event_without_its_payload(app: Application) {
        park_bob(&app).await;

        for command in ["lamport:parked", "lamport:parked Seats"] {
            app.command(command)
                .await
                .assert_successful()
                .assert_output_contains("Seats")
                .assert_output_contains("Enrolled")
                .assert_output_contains("2026-12-20 09:00:10")
                .assert_output_contains("bob does not fit")
                .assert_output_missing("4111");
        }
        let listed = lamport::parked(Some("Seats")).await.unwrap();
        let failures: Vec<(u64, u32, usize)> = listed[0]
            .failures
            .iter()
            .map(|failure| (failure.position.value(), failure.attempts, failure.waiting))
            .collect();
        assert_eq!(failures, [(1, 1, 1)], "bob's second enrollment waits for his first");
    }

    #[laravel::test(app = seats)]
    async fn lamport_parked_says_when_nothing_is_parked(app: Application) {
        read_models().await;

        app.command("lamport:parked")
            .await
            .assert_successful()
            .assert_error_output_contains("No event processor has parked events.");
        app.command("lamport:parked Seats")
            .await
            .assert_successful()
            .assert_error_output_contains("The processor `Seats` has no parked events.");
        app.command("lamport:parked Nobody")
            .await
            .assert_failed()
            .assert_error_output_contains("no processor is named `Nobody`");
    }

    #[laravel::test(app = seats)]
    async fn lamport_retry_parked_makes_every_failed_event_due_at_once(app: Application) {
        park_bob(&app).await;
        app.travel_to(start() + std::time::Duration::from_secs(3));

        app.command("lamport:retry-parked Seats")
            .await
            .assert_successful()
            .assert_error_output_contains("1 failed event of `Seats` will be tried again at its next run.");
        let next_try: Vec<(Timestamp,)> =
            db::query!("SELECT retry_at FROM lamport_parked WHERE processor = 'Seats' AND retry_at IS NOT NULL")
                .select_as()
                .await
                .unwrap();
        assert_eq!(next_try, [(start() + std::time::Duration::from_secs(3),)]);
        app.command("lamport:retry-parked Nobody")
            .await
            .assert_failed()
            .assert_error_output_contains("no processor is named `Nobody`");
    }

    #[laravel::test(app = seats)]
    async fn the_queue_workers_tick_counts_each_processors_parked_events(app: Application) {
        let metrics = recording();
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "bob"), ("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();

        app.tick("lamport:measure").await.unwrap();

        assert_eq!(
            metrics.snapshot().get(
                PROCESSOR_PARKED_EVENTS,
                &[("context", "lamport"), ("processor", "Seats")]
            ),
            Some(2.0),
            "the failed event and the one waiting for it"
        );
    }
}
