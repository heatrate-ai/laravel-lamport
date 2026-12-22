//! Pruning the inbox: done and rejected commands leave it once they are older than the window.

use std::time::Duration;

use lamport::Store;
use laravel::testing::prelude::*;

use crate::submit::enroll;

#[laravel::test(app = crate::submit::in_memory)]
async fn the_memory_store_keeps_its_inbox(app: Application) {
    let first = lamport::submit(enroll("ada"), "req-1").await.unwrap();
    lamport::work().await.unwrap().unwrap();

    let pruned = app.resolve::<Store>().await.prune_commands(Duration::ZERO).await;

    let repeat = lamport::submit(enroll("ada"), "req-1").await.unwrap();
    assert_eq!(pruned, Ok(0));
    assert_eq!((repeat.id, repeat.deduplicated), (first.id, true));
}

mod slow {
    use std::time::Duration;

    use lamport::{CommandStatus, ContextName, Personal, Store};
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use crate::personal_commands::{register, registering, registrations};
    use crate::submit::{Broken, Refuse, enroll};
    use crate::support::configure;

    const DAY: Duration = Duration::from_hours(24);

    /// Lamport on `PostgreSQL`, with a receipt window of a day and commands that are dead after
    /// one failure.
    fn on_postgres() -> Application {
        registering(configure())
            .with_env("LAMPORT_RECEIPT_WINDOW", "1")
            .with_env("LAMPORT_COMMAND_MAX_ATTEMPTS", "1")
            .create()
    }

    /// The commands in the inbox `table`: key and status, by key.
    async fn inbox(table: &str) -> Vec<(String, String)> {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!(
                "SELECT idempotency_key, status FROM {table} ORDER BY idempotency_key"
            )))
            .select_as::<(String, String)>()
            .await
            .unwrap()
    }

    /// Works the default context's inbox until nothing is available.
    async fn work_all() {
        while lamport::work().await.unwrap().is_some() {}
    }

    fn pair(key: &str, status: &str) -> (String, String) {
        (key.to_owned(), status.to_owned())
    }

    #[laravel::test(app = on_postgres)]
    async fn done_and_rejected_commands_older_than_the_window_leave_every_inbox(app: Application) {
        let start: Timestamp = "2026-12-14T09:00:00Z".parse().unwrap();
        // The newer ones first, so the old pending one is never worked.
        app.travel_to(start + 48.hours());
        lamport::submit(enroll("ada"), "new-done").await.unwrap();
        lamport::submit(Refuse, "new-rejected").await.unwrap();
        work_all().await;
        app.travel_to(start);
        lamport::submit(enroll("bob"), "old-done").await.unwrap();
        lamport::submit(Refuse, "old-rejected").await.unwrap();
        lamport::submit(Broken, "old-dead").await.unwrap();
        work_all().await;
        lamport::submit(enroll("cy"), "old-done")
            .context("billing")
            .await
            .unwrap();
        lamport::work().context("billing").await.unwrap().unwrap();
        lamport::submit(enroll("di"), "old-pending").await.unwrap();
        app.travel_to(start + 60.hours());
        let store = app.resolve::<Store>().await;

        let pruned = store.prune_commands(DAY).await;

        assert_eq!(pruned, Ok(3));
        assert_eq!(
            inbox("lamport_commands").await,
            [
                pair("new-done", "done"),
                pair("new-rejected", "rejected"),
                pair("old-dead", "dead"),
                pair("old-pending", "pending"),
            ]
        );
        assert_eq!(inbox("billing_commands").await, []);
        assert_eq!(store.dead_letters(&ContextName::default()).await.unwrap().len(), 1);
        assert_eq!(store.prune_commands(DAY).await, Ok(0));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_repeat_under_a_pruned_key_submits_the_command_again(app: Application) {
        let first = lamport::submit(enroll("ada"), "req-1").await.unwrap();
        work_all().await;
        app.travel(2.days());

        lamport::prune_commands().await.unwrap();

        let again = lamport::submit(enroll("ada"), "req-1").await.unwrap();
        assert_eq!((again.status, again.deduplicated), (CommandStatus::Pending, false));
        assert_ne!(again.id, first.id);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_pruned_commands_personal_data_goes_with_it_and_its_events_stays(app: Application) {
        let kept = async || {
            db::query!("SELECT count(*) FROM lamport_personal")
                .scalar::<i64>()
                .await
                .unwrap()
        };
        lamport::submit(register("ada"), "req-1").await.unwrap();
        work_all().await;
        assert_eq!(kept().await, Some(2), "the command's and its event's");
        app.travel(2.days());

        lamport::prune_commands().await.unwrap();

        assert_eq!(kept().await, Some(1));
        let emails: Vec<Personal<String>> = registrations(&app).await.into_iter().map(|event| event.email).collect();
        assert_eq!(emails, ["ada@example.com".to_owned().into()]);
    }
}
