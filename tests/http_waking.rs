//! Waking on commits, over HTTP: with the tick `lamport:wake` running, a subscription shows in
//! the roster, and a durable one is done, well before the next three-second poll.
//!
//! Only `PostgreSQL` sends notifications, and only once a transaction commits, so these cases run
//! on a database of their own, which commits, rather than on a copy that rolls back.

mod slow {
    use std::time::{Duration, Instant};

    use laravel::config::database::ConnectionConfig;
    use laravel::db::{AssertSqlSafe, DatabaseManager, connection};
    use laravel::testing::prelude::*;

    use crate::http_courses::{define, subscribe, subscribe_durably};
    use crate::support::database_url;
    use crate::workbench;

    /// The tick that waits for notifications.
    const WAKE: &str = "lamport:wake";

    /// What a woken worker takes at most.
    const WITHIN: Duration = Duration::from_secs(1);

    /// The connection to the server's `postgres` database, which creates and drops this test's.
    const ADMIN: &str = "admin";

    /// This test's database. It is the only test that uses it, and drops it first, so a failed
    /// run leaves it behind until the next.
    const OWN: &str = "lamport_waking";

    /// The workbench on this process's database, which commits.
    fn committing() -> Application {
        workbench::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("LAMPORT_STORE", "postgres")
            .with_env("DATABASE_URL", database_url(OWN))
            .create()
    }

    /// Runs `sql` on the server's `postgres` database.
    async fn admin(sql: String) {
        connection(ADMIN)
            .unwrap()
            .query(AssertSqlSafe(sql))
            .statement()
            .await
            .unwrap();
    }

    /// Creates this process's database afresh, and migrates it.
    async fn migrated(app: &Application) {
        app.resolve::<DatabaseManager>()
            .await
            .add_connection(ADMIN, ConnectionConfig::new(database_url("postgres")));
        admin(format!("DROP DATABASE IF EXISTS {OWN} WITH (FORCE)")).await;
        admin(format!("CREATE DATABASE {OWN}")).await;
        app.command("migrate --force").await.assert_successful();
    }

    /// Runs the tick while `act` sends its requests, again and again until `done` holds, as a
    /// queue worker runs it. Returns how long that took.
    async fn woken<F: Future<Output = bool>>(
        app: &Application,
        act: impl Future<Output = ()>,
        done: impl Fn() -> F,
    ) -> Duration {
        let started = Instant::now();
        let ticking = async {
            loop {
                app.tick(WAKE).await.unwrap();
                if done().await || started.elapsed() > WITHIN * 5 {
                    break;
                }
            }
        };
        laravel::task::join!(ticking, act);
        started.elapsed()
    }

    async fn roster(app: &Application, course: &str) -> serde_json::Value {
        app.get(format!("/api/courses/{course}/roster"))
            .await
            .assert_ok()
            .json()
    }

    #[laravel::test(app = committing)]
    async fn a_queue_worker_shows_a_subscription_and_carries_out_a_durable_one_at_once(app: Application) {
        migrated(&app).await;
        define(&app, "rust-101", 10).await.assert_created();
        // The first run opens the connection and catches up.
        app.tick(WAKE).await.unwrap();

        let shown = woken(
            &app,
            async {
                subscribe(&app, "rust-101", "ada").await.assert_created();
            },
            async || roster(&app, "rust-101").await == json!(["ada"]),
        )
        .await;
        let done = woken(
            &app,
            async {
                subscribe_durably(&app, "rust-101", "grace", "req-1")
                    .await
                    .assert_accepted();
            },
            // The worker's own append wakes the roster in the next run.
            async || {
                subscribe_durably(&app, "rust-101", "grace", "req-1").await.json()["status"] == "done"
                    && roster(&app, "rust-101").await == json!(["ada", "grace"])
            },
        )
        .await;

        assert_eq!(roster(&app, "rust-101").await, json!(["ada", "grace"]));
        subscribe_durably(&app, "rust-101", "grace", "req-1")
            .await
            .assert_json_path("status", "done");
        assert!(shown < WITHIN, "the roster showed the subscription after {shown:?}");
        assert!(done < WITHIN, "the durable subscription showed after {done:?}");
        admin(format!("DROP DATABASE {OWN} WITH (FORCE)")).await;
    }
}
