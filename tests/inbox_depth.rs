//! `Store::inbox_depth`, and the gauge of it that `lamport:work` and the queue workers' tick
//! record.

use std::time::Duration;

use lamport::metrics::INBOX_DEPTH;
use lamport::{ContextName, Failure, Store};
use laravel::testing::prelude::*;

use crate::submit::{enroll, in_memory};
use crate::support::recording;

/// Submits three commands to the default context, then rejects one, makes one wait out a
/// backoff, and claims the third, leaving two pending.
async fn the_inbox_depth_counts_pending_commands_waiting_or_held(store: &Store) {
    let context = ContextName::default();
    for (student, key) in [("ada", "req-1"), ("bob", "req-2"), ("cy", "req-3")] {
        lamport::submit(enroll(student), key).await.unwrap();
    }
    let lease = Duration::from_secs(60);
    let rejected = store.claim(&context, lease).await.unwrap().unwrap();
    store
        .fail(&context, &rejected, &Failure::Rejected("the course is full".to_owned()))
        .await
        .unwrap();
    let retried = store.claim(&context, lease).await.unwrap().unwrap();
    store
        .fail(
            &context,
            &retried,
            &Failure::Retry {
                error: "the database was down".to_owned(),
                delay: Duration::from_secs(60),
            },
        )
        .await
        .unwrap();
    store.claim(&context, lease).await.unwrap().unwrap();

    assert_eq!(store.inbox_depth(&context).await, Ok(2));
}

#[laravel::test(app = in_memory)]
async fn the_memory_stores_inbox_depth_counts_pending_commands_waiting_or_held(app: Application) {
    the_inbox_depth_counts_pending_commands_waiting_or_held(&*app.resolve::<Store>().await).await;
}

#[laravel::test(app = in_memory)]
async fn lamport_work_records_the_inbox_depth_of_each_context_it_works(app: Application) {
    let metrics = recording();
    lamport::submit(enroll("ada"), "req-1").await.unwrap();
    lamport::submit(enroll("bob"), "req-2").await.unwrap();

    app.command("lamport:work --stop-when-empty").await.assert_successful();

    let recorded = metrics.snapshot();
    assert_eq!(recorded.get(INBOX_DEPTH, &[("context", "lamport")]), Some(2.0));
}

pub mod slow {
    use lamport::Store;
    use lamport::metrics::INBOX_DEPTH;
    use laravel::testing::prelude::*;

    use crate::submit::enroll;
    use crate::submit::slow::on_postgres;
    use crate::support::recording;

    #[laravel::test(app = on_postgres)]
    async fn the_postgres_inbox_depth_counts_pending_commands_waiting_or_held(app: Application) {
        super::the_inbox_depth_counts_pending_commands_waiting_or_held(&*app.resolve::<Store>().await).await;
    }

    #[laravel::test(app = on_postgres)]
    async fn the_queue_workers_tick_records_every_contexts_inbox_depth(app: Application) {
        let metrics = recording();
        lamport::submit(enroll("ada"), "req-1").await.unwrap();
        lamport::submit(enroll("bob"), "req-2")
            .context("billing")
            .await
            .unwrap();
        lamport::submit(enroll("cy"), "req-3").context("billing").await.unwrap();

        app.tick("lamport:measure").await.unwrap();

        let recorded = metrics.snapshot();
        assert_eq!(
            (
                recorded.get(INBOX_DEPTH, &[("context", "lamport")]),
                recorded.get(INBOX_DEPTH, &[("context", "billing")]),
            ),
            (Some(1.0), Some(2.0))
        );
    }
}
