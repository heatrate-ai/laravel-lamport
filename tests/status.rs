//! `lamport:processors` and `lamport::processors()`: where each processor is, how far behind, and
//! what it parked.

mod slow {
    use lamport::{Append, ContextName, Store};
    use laravel::testing::prelude::*;

    use lamport::metrics::PROCESSOR_LAG_EVENTS;

    use crate::parked::slow::park_bob;
    use crate::process::slow::{append, read_models, roster_and_broken, seats};
    use crate::support::{event, recording};

    /// Appends `count` enrollments of carol that no processor has run.
    async fn appended_since(app: &Application, count: usize) {
        let events = (0..count).map(|_| event("Enrolled", &[("student", "carol")])).collect();
        app.resolve::<Store>()
            .await
            .append(
                &ContextName::default(),
                &Append {
                    events,
                    ..Append::default()
                },
            )
            .await
            .unwrap();
    }

    #[laravel::test(app = seats)]
    async fn lamport_processors_shows_where_each_processor_is_without_a_payload(app: Application) {
        park_bob(&app).await;
        appended_since(&app, 2).await;

        for command in ["lamport:processors", "lamport:processors Seats"] {
            app.command(command)
                .await
                .assert_successful()
                .assert_output_contains("Seats")
                .assert_output_contains("lamport")
                .assert_output_contains("student")
                .assert_output_missing("4111");
        }
        let listed = lamport::processors(None).await.unwrap();
        let [state] = listed.as_slice() else {
            panic!("one processor is registered: {listed:?}");
        };
        let status = state.status;

        assert_eq!((state.processor.as_str(), state.context.as_str()), ("Seats", "lamport"));
        assert_eq!(state.park_by.as_ref().map(lamport::TagKey::as_str), Some("student"));
        assert_eq!(
            (
                status.position.value(),
                status.head.value(),
                status.behind(),
                status.failed,
                status.waiting
            ),
            (3, 5, 2, 1, 1),
            "bob's first enrollment failed, his second waits, and carol's two are still to come"
        );
    }

    #[laravel::test(app = seats)]
    async fn lamport_processors_refuses_a_name_no_processor_has(app: Application) {
        read_models().await;

        app.command("lamport:processors Nobody")
            .await
            .assert_failed()
            .assert_error_output_contains("no processor is named `Nobody`");
        let refused = lamport::processors(Some("Nobody")).await.unwrap_err();
        assert!(
            refused.to_string().contains("no processor is named `Nobody`"),
            "{refused}"
        );
    }

    #[laravel::test(app = roster_and_broken)]
    async fn the_queue_workers_tick_shows_the_lag_of_a_processor_that_fails_every_run(app: Application) {
        let metrics = recording();
        read_models().await;
        let lag = |processor: &str| {
            metrics.snapshot().get(
                PROCESSOR_LAG_EVENTS,
                &[("context", "lamport"), ("processor", processor)],
            )
        };
        append(&app, "lamport", &[("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();

        app.tick("lamport:measure").await.unwrap();
        let first = (lag("Broken"), lag("Roster"));
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "ada")]).await;
        lamport::process().await.unwrap();
        app.tick("lamport:measure").await.unwrap();

        assert_eq!(first, (Some(1.0), Some(0.0)));
        assert_eq!(
            (lag("Broken"), lag("Roster")),
            (Some(3.0), Some(0.0)),
            "Broken fails at bob every run, so its lag rises with each event appended"
        );
    }
}
