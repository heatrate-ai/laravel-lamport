//! `lamport::replay` and `lamport:replay`: a read model emptied and built again from the first
//! event.

mod slow {
    use lamport::{Criterion, Progress, Replayed, StoredEvent};
    use laravel::db;
    use laravel::testing::prelude::*;

    use crate::process::slow::{
        Broken, Roster, advanced, append, checkpoints, insert, named, panicking_and_roster, parked, read_models,
        roster, seats, student, students, with,
    };

    /// Keeps a roster in `broken`, but fails to reset it, after deleting its rows.
    struct Stubborn;

    impl lamport::Processor for Stubborn {
        const NAME: &'static str = "Stubborn";

        fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
            named("Enrolled")
        }

        async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
            insert("broken", student(event)).await
        }

        async fn reset(&self) -> laravel::Result<()> {
            db::query!("DELETE FROM broken").statement().await?;
            Err(laravel::Error::msg("the roster is in use"))
        }
    }

    fn stubborn() -> Application {
        with(|processors| {
            processors.add(Stubborn).add(Roster);
        })
        .create()
    }

    /// Adds `student` to the roster behind the processor's back, as a stale row would be.
    async fn stale(student: &str) {
        insert("roster", student.to_owned()).await.unwrap();
    }

    #[laravel::test(app = roster)]
    async fn a_replay_builds_the_read_model_again_from_the_first_event(app: Application) {
        read_models().await;
        append(
            &app,
            "lamport",
            &[("Enrolled", "ada"), ("Charged", "ada"), ("Enrolled", "bob")],
        )
        .await;
        lamport::process().await.unwrap();
        stale("zed").await;

        let replayed = lamport::replay("Roster").await.unwrap();

        assert_eq!(replayed, Replayed::Rewound(advanced("Roster", 0, 3, 2)));
        assert_eq!(
            students("roster").await,
            ["ada", "bob"],
            "the same as processing incrementally"
        );
        assert_eq!(checkpoints("lamport_checkpoints").await, [("Roster".to_owned(), 3)]);
    }

    #[laravel::test(app = stubborn)]
    async fn a_failed_reset_leaves_the_read_model_and_its_checkpoint_as_they_were(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada")]).await;
        lamport::process().await.unwrap();

        let replayed = lamport::replay("Stubborn").await.unwrap();

        assert!(
            matches!(&replayed, Replayed::NotRewound { error, .. } if error.contains("the roster is in use")),
            "{replayed:?}"
        );
        assert_eq!(students("broken").await, ["ada"], "the reset's delete rolled back");
        assert_eq!(
            checkpoints("lamport_checkpoints").await,
            [("Roster".to_owned(), 1), ("Stubborn".to_owned(), 1)]
        );
    }

    #[laravel::test(app = panicking_and_roster)]
    async fn a_reset_that_panics_fails_and_changes_nothing(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada")]).await;
        lamport::process().await.unwrap();

        app.command("lamport:replay Panicking")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains(
                "Replaying `Panicking` failed: its reset failed, so nothing changed: it panicked: the roster is in use",
            );

        assert_eq!(students("broken").await, ["ada"], "the reset's delete rolled back");
    }

    #[laravel::test(app = roster)]
    async fn lamport_replay_rebuilds_a_read_model_and_says_how_far(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();
        stale("zed").await;

        app.command("lamport:replay Roster")
            .await
            .assert_successful()
            .assert_error_output_contains("Replayed `Roster`: 2 events applied, up to position 2.");

        assert_eq!(students("roster").await, ["ada", "bob"]);
    }

    #[laravel::test(app = seats)]
    async fn lamport_replay_says_how_many_events_it_parked(app: Application) {
        read_models().await;
        append(
            &app,
            "lamport",
            &[("Enrolled", "ada"), ("Enrolled", "bob"), ("Enrolled", "bob")],
        )
        .await;

        app.command("lamport:replay Seats")
            .await
            .assert_successful()
            .assert_error_output_contains("Replayed `Seats`: 1 event applied and 2 parked, up to position 3.");
    }

    #[laravel::test(app = seats)]
    async fn a_replay_lets_go_of_the_events_its_processor_parked(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;
        lamport::process().await.unwrap();

        let replayed = lamport::replay("Seats").await.unwrap();

        assert_eq!(replayed, Replayed::Rewound(parked(0, 2, 1, 1)));
        assert_eq!(
            rows().await,
            [(1, 1)],
            "bob's event failed once since the replay, and is tried again"
        );
    }

    #[laravel::test(app = seats)]
    async fn a_processor_that_parks_by_another_tag_fails_until_it_is_replayed(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada")]).await;
        db::query!(
            "INSERT INTO lamport_parked (processor, position, tag_key, tag_values) \
             VALUES ('Seats', 0, 'course', ARRAY['rust'])"
        )
        .statement()
        .await
        .unwrap();

        let processed = lamport::process().await.unwrap();
        let replayed = lamport::replay("Seats").await.unwrap();

        assert_eq!(
            processed[0].progress,
            Progress::Failed {
                error: "invalid input: the processor `Seats` parked events by the tag `course`; replay it to park \
                        by `student`"
                    .to_owned()
            }
        );
        assert_eq!(replayed, Replayed::Rewound(parked(0, 1, 1, 0)));
        assert_eq!(rows().await, []);
    }

    /// The position and attempts of each event `Seats` parked.
    async fn rows() -> Vec<(i64, i32)> {
        db::query!("SELECT position, attempts FROM lamport_parked WHERE processor = 'Seats' ORDER BY position")
            .select_as()
            .await
            .unwrap()
    }

    #[laravel::test(app = stubborn)]
    async fn lamport_replay_fails_when_the_reset_fails(app: Application) {
        read_models().await;

        app.command("lamport:replay Stubborn")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains(
                "Replaying `Stubborn` failed: its reset failed, so nothing changed: the roster is in use",
            );
    }

    #[laravel::test(app = roster)]
    async fn lamport_replay_refuses_a_processor_it_does_not_know(app: Application) {
        app.command("lamport:replay Waitlist")
            .await
            .assert_failed()
            .assert_error_output_contains("no processor is named `Waitlist`");
    }

    fn broken() -> Application {
        with(|processors| {
            processors.add(Broken);
        })
        .create()
    }

    #[laravel::test(app = broken)]
    async fn a_replay_whose_rebuild_fails_says_the_read_model_was_emptied(app: Application) {
        read_models().await;
        append(&app, "lamport", &[("Enrolled", "ada"), ("Enrolled", "bob")]).await;

        let replayed = lamport::replay("Broken").await.unwrap();

        assert!(
            matches!(&replayed, Replayed::Rewound(processed)
                if matches!(&processed.progress, Progress::Failed { error } if error.contains("bob does not fit"))),
            "{replayed:?}"
        );
        app.command("lamport:replay Broken")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("Rebuilding `Broken` failed: bob does not fit")
            .assert_error_output_contains("Its read model was emptied");
    }
}
