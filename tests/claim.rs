//! `Store::claim`: a pending command taken for one attempt, under a committed lease.

use std::time::Duration;

use lamport::{ContextName, Error, Store};
use laravel::testing::prelude::*;

use crate::submit::in_memory;

const LEASE: Duration = Duration::from_secs(30);

#[laravel::test(app = in_memory)]
async fn the_memory_store_has_no_inbox_to_claim_from(app: Application) {
    let store = app.resolve::<Store>().await;

    let claimed = store.claim(&ContextName::default(), LEASE).await;

    assert_eq!(
        claimed,
        Err(Error::Unsupported(
            "durable commands need the PostgreSQL store".to_owned()
        ))
    );
}

mod slow {
    use std::collections::BTreeSet;

    use lamport::{
        AppendId, Claimed, CommandId, CommandName, ContextName, ContextTables, Error, NewCommand, Payload, Store,
    };
    use laravel::db;
    use laravel::testing::prelude::*;
    use laravel::time::Timestamp;

    use super::LEASE;
    use crate::submit::enroll;
    use crate::submit::slow::on_postgres;

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    async fn store(app: &Application) -> Store {
        (*app.resolve::<Store>().await).clone()
    }

    async fn submit(student: &str) -> CommandId {
        lamport::submit(enroll(student), format!("req-{student}"))
            .await
            .unwrap()
            .id
    }

    fn default() -> ContextName {
        ContextName::default()
    }

    #[laravel::test(app = on_postgres)]
    async fn an_empty_inbox_has_nothing_to_claim(app: Application) {
        let claimed = store(&app).await.claim(&default(), LEASE).await.unwrap();

        assert_eq!(claimed, None);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_claim_takes_the_command_for_its_first_attempt_and_holds_it_for_the_lease(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = submit("ada").await;
        app.travel_to(at("2026-12-14T09:00:05Z"));

        let claimed = store(&app).await.claim(&default(), LEASE).await.unwrap();

        assert_eq!(
            claimed,
            Some(Claimed {
                id,
                key: AppendId::new("req-ada").unwrap(),
                name: CommandName::new("Enroll").unwrap(),
                payload: Payload::from_json(r#"{"course":"c1","student":"ada"}"#).unwrap(),
                attempts: 1,
            })
        );
        let (attempts, leased) = db::query!(
            "SELECT attempts, locked_until = '2026-12-14T09:00:35Z' AND updated_at = '2026-12-14T09:00:05Z' \
             AND status = 'pending' FROM lamport_commands"
        )
        .select_one_as::<(i32, bool)>()
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempts, 1);
        assert!(
            leased,
            "held until the lease ends, by Laravel's clock, and still pending"
        );
    }

    #[laravel::test(app = on_postgres)]
    async fn the_command_available_longest_is_claimed_first(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let first = submit("ada").await;
        let second = submit("grace").await;
        let third = submit("alan").await;
        // The first was put back, as a retry's backoff does, behind the others.
        db::query!(
            "UPDATE lamport_commands SET available_at = '2026-12-14T09:00:05Z' WHERE idempotency_key = 'req-ada'"
        )
        .statement()
        .await
        .unwrap();
        app.travel_to(at("2026-12-14T09:00:10Z"));
        let store = store(&app).await;

        let mut order = Vec::new();
        while let Some(claimed) = store.claim(&default(), LEASE).await.unwrap() {
            order.push(claimed.id);
        }

        assert_eq!(order, [second, third, first]);
    }

    #[laravel::test(app = on_postgres)]
    async fn a_leased_command_is_claimed_again_on_its_next_attempt_once_the_lease_runs_out(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        let id = submit("ada").await;
        let store = store(&app).await;
        store.claim(&default(), LEASE).await.unwrap().unwrap();

        let while_leased = store.claim(&default(), LEASE).await.unwrap();
        app.travel_to(at("2026-12-14T09:00:29Z"));
        let just_before = store.claim(&default(), LEASE).await.unwrap();
        app.travel_to(at("2026-12-14T09:00:30Z"));
        let once_it_ran_out = store.claim(&default(), LEASE).await.unwrap().unwrap();

        assert_eq!(while_leased, None);
        assert_eq!(just_before, None);
        assert_eq!((once_it_ran_out.id, once_it_ran_out.attempts), (id, 2));
    }

    #[laravel::test(app = on_postgres)]
    async fn only_a_pending_command_whose_time_has_come_is_claimed(app: Application) {
        app.travel_to(at("2026-12-14T09:00:00Z"));
        for student in ["done", "rejected", "dead"] {
            submit(student).await;
        }
        db::query!("UPDATE lamport_commands SET status = substr(idempotency_key, 5)")
            .statement()
            .await
            .unwrap();
        let later = submit("later").await;
        db::query!(
            "UPDATE lamport_commands SET available_at = '2026-12-14T10:00:00Z' WHERE idempotency_key = 'req-later'"
        )
        .statement()
        .await
        .unwrap();
        let store = store(&app).await;

        let before_its_time = store.claim(&default(), LEASE).await.unwrap();
        app.travel_to(at("2026-12-14T10:00:00Z"));
        let at_its_time = store.claim(&default(), LEASE).await.unwrap().map(|claimed| claimed.id);

        assert_eq!(before_its_time, None);
        assert_eq!(at_its_time, Some(later));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_claim_takes_from_the_inbox_of_its_context(app: Application) {
        let billed = lamport::submit(enroll("ada"), "req-1")
            .context("billing")
            .await
            .unwrap()
            .id;
        let store = store(&app).await;

        let from_default = store.claim(&default(), LEASE).await.unwrap();
        let from_billing = store.claim(&ContextName::new("billing").unwrap(), LEASE).await.unwrap();

        assert_eq!(from_default, None);
        assert_eq!(from_billing.map(|claimed| claimed.id), Some(billed));
    }

    #[laravel::test(app = on_postgres)]
    async fn a_lease_of_zero_is_refused(app: Application) {
        submit("ada").await;

        let claimed = store(&app).await.claim(&default(), std::time::Duration::ZERO).await;

        assert_eq!(
            claimed,
            Err(Error::Invalid("a command's lease must be longer than zero".to_owned()))
        );
    }

    #[laravel::test(app = crate::support::committing)]
    async fn twenty_workers_claiming_at_once_each_take_a_different_command_fifty_times(app: Application) {
        use crate::support::committed::{COMMITTED, committed_database, drop_tables};

        committed_database(&app).await;
        // Each process has a context of its own, so runs at once never drop each other's tables.
        let context = ContextName::new(format!("claim_race_{}", std::process::id())).unwrap();
        let tables = ContextTables {
            connection: Some(COMMITTED.to_owned()),
            ..ContextTables::new(&context).unwrap()
        };
        drop_tables(&tables).await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap();
        let store = Store::postgres([(context.clone(), tables.clone())]).unwrap();

        for round in 0..50 {
            let mut submitted = BTreeSet::new();
            for n in 0..10 {
                let key = AppendId::new(format!("req-{round}-{n}")).unwrap();
                let command = NewCommand::from_command(&enroll(&format!("s{n}")), key).unwrap();
                submitted.insert(store.submit(&context, &command).await.unwrap().id);
            }
            let workers: Vec<_> = (0..20)
                .map(|_| {
                    let (store, context) = (store.clone(), context.clone());
                    laravel::task::spawn(async move { store.claim(&context, LEASE).await })
                })
                .collect();

            let mut claimed = Vec::new();
            for worker in workers {
                if let Some(command) = worker.await.unwrap().unwrap() {
                    claimed.push(command.id);
                }
            }
            claimed.sort();
            let all: Vec<_> = submitted.into_iter().collect();
            assert_eq!(claimed, all, "round {round}: each command claimed once");
        }

        drop_tables(&tables).await;
    }
}
