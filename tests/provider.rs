//! `LamportServiceProvider`: the store it registers, what it refuses at boot, and what it schedules.

use lamport::config::Lamport;
use lamport::{Append, ContextName, LamportServiceProvider, Limits, Position, Store};
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;

use crate::support::event;

/// Returns a test application with the provider and the environment variables `env`.
fn configure(env: &[(&str, &str)]) -> ApplicationBuilder {
    let builder = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(LamportServiceProvider);
        });
    env.iter()
        .fold(builder, |builder, (key, value)| builder.with_env(*key, *value))
}

/// Returns a test application keeping events in memory.
fn in_memory() -> Application {
    configure(&[("LAMPORT_STORE", "memory")]).create()
}

/// An append of one event, under `id` if given.
fn one_event(id: Option<&str>) -> Append {
    Append {
        events: vec![event("A", &[])],
        id: id.map(|id| lamport::AppendId::new(id).unwrap()),
        ..Append::default()
    }
}

/// Returns the message of the error that stops `app` from booting.
async fn boot_error(app: Application) -> String {
    format!("{:#}", app.boot().await.unwrap_err())
}

#[tokio::test]
async fn the_provider_registers_one_store_for_the_application() {
    let app = in_memory();
    app.boot().await.unwrap();

    app.resolve::<Store>()
        .await
        .append(&ContextName::default(), &one_event(None))
        .await
        .unwrap();

    let read = app
        .resolve::<Store>()
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap();
    assert_eq!(read.events.len(), 1);
}

#[tokio::test]
async fn boot_refuses_a_table_name_that_breaks_the_rule() {
    let app = configure(&[("LAMPORT_STORE", "memory"), ("LAMPORT_EVENTS_TABLE", "Ledger")]).create();

    let message = boot_error(app).await;

    assert!(
        message.contains("a table name must start with a lowercase letter or an underscore"),
        "{message}"
    );
}

#[tokio::test]
async fn boot_refuses_a_table_two_contexts_claim() {
    let app = configure(&[("LAMPORT_STORE", "memory")])
        .with_config(|config, env| {
            config.section_mut::<Lamport>().add_context(env, "billing").events_table = "lamport_events".to_owned();
        })
        .create();

    let message = boot_error(app).await;

    assert!(
        message.contains("the table `lamport_events` is used by two contexts, or twice by one"),
        "{message}"
    );
}

#[tokio::test]
async fn boot_refuses_a_zero_command_lease_or_max_attempts() {
    let lease = configure(&[("LAMPORT_STORE", "memory"), ("LAMPORT_COMMAND_LEASE", "0")]).create();
    let attempts = configure(&[("LAMPORT_STORE", "memory"), ("LAMPORT_COMMAND_MAX_ATTEMPTS", "0")]).create();

    let lease = boot_error(lease).await;
    let attempts = boot_error(attempts).await;

    assert!(
        lease.contains("LAMPORT_COMMAND_LEASE must be at least one second"),
        "{lease}"
    );
    assert!(
        attempts.contains("LAMPORT_COMMAND_MAX_ATTEMPTS must be at least 1"),
        "{attempts}"
    );
}

/// A worker would otherwise retry it every few seconds, and never wake.
#[tokio::test]
async fn boot_refuses_a_listen_url_that_is_not_postgresql_without_quoting_it() {
    for url in ["mysql://app:s3cret-a@db/shop", "postgres://app:s3cret-b@db:port/shop"] {
        let app = configure(&[("LAMPORT_STORE", "memory"), ("LAMPORT_LISTEN_URL", url)]).create();

        let message = boot_error(app).await;

        assert!(message.contains("the listen URL of the context `lamport`"), "{message}");
        assert!(!message.contains("s3cret"), "{message}");
    }
}

#[tokio::test]
async fn boot_refuses_a_zero_payload_or_tag_limit_or_snapshot_threshold() {
    for variable in [
        "LAMPORT_MAX_PAYLOAD_BYTES",
        "LAMPORT_MAX_TAGS",
        "LAMPORT_SNAPSHOT_EVERY",
    ] {
        let app = configure(&[("LAMPORT_STORE", "memory"), (variable, "0")]).create();

        let message = boot_error(app).await;

        assert!(message.contains(&format!("{variable} must be at least 1")), "{message}");
    }
}

/// On both engines, and on the fake, so a test refuses what the application would.
#[tokio::test]
async fn the_applications_store_has_the_configured_limits() {
    let limits = Limits {
        max_payload_bytes: 1024,
        max_tags: 4,
    };
    let limited = |store| {
        configure(&[
            ("LAMPORT_STORE", store),
            ("LAMPORT_MAX_PAYLOAD_BYTES", "1024"),
            ("LAMPORT_MAX_TAGS", "4"),
        ])
        .create()
    };

    for store in ["memory", "postgres"] {
        assert_eq!(limited(store).resolve::<Store>().await.limits(), limits, "{store}");
    }

    let app = limited("memory");
    let _lamport = lamport::testing::fake(&app);
    assert_eq!(app.resolve::<Store>().await.limits(), limits, "the fake");
}

/// On PostgreSQL, where the store notifies; the memory store has no one to notify.
#[tokio::test]
async fn the_applications_store_notifies_unless_turned_off() {
    let store = |notify: &str| configure(&[("LAMPORT_STORE", "postgres"), ("LAMPORT_NOTIFY", notify)]).create();

    assert!(store("true").resolve::<Store>().await.notifies());
    assert!(!store("false").resolve::<Store>().await.notifies());
}

/// Nothing would wake the tick that waits for notifications, so there is none.
#[tokio::test]
#[should_panic(expected = "no tick is named `lamport:wake`")]
async fn without_notifications_queue_workers_have_no_wake_tick() {
    let app = configure(&[("LAMPORT_STORE", "postgres"), ("LAMPORT_NOTIFY", "false")]).create();

    let _ = app.tick("lamport:wake").await;
}

#[tokio::test]
async fn boot_refuses_a_default_context_that_is_not_declared() {
    let app = configure(&[("LAMPORT_STORE", "memory")])
        .with_config(|config, _| {
            config.section_mut::<Lamport>().default_context = "shop".to_owned();
        })
        .create();

    let message = boot_error(app).await;

    assert!(
        message.contains("the default context `shop` is not declared"),
        "{message}"
    );
}

#[laravel::test(app = in_memory)]
async fn the_provider_prunes_receipts_commands_snapshots_and_personal_data_every_day(app: Application) {
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("lamport:prune-receipts")
        .assert_output_contains("lamport:prune-commands")
        .assert_output_contains("lamport:prune-snapshots")
        .assert_output_contains("lamport:prune-personal")
        .assert_output_contains("0 0 * * *");
}

mod slow {
    use lamport::{ContextName, Position, Store};
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;

    use super::one_event;
    use crate::support::{committing_config, configure};
    use lamport::LamportServiceProvider;
    use lamport::config::Lamport;

    fn on_postgres() -> Application {
        configure()
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_env("LAMPORT_RECEIPT_WINDOW", "1")
            .with_env("LAMPORT_SNAPSHOT_WINDOW", "1")
            .with_config(|config, env| {
                // The suite's migrations create the `billing` context's tables too.
                config.section_mut::<Lamport>().add_context(env, "billing");
            })
            .create()
    }

    #[laravel::test(app = on_postgres)]
    async fn the_postgres_store_keeps_events_in_the_configured_tables(app: Application) {
        app.resolve::<Store>()
            .await
            .append(&ContextName::default(), &one_event(None))
            .await
            .unwrap();

        let read = crate::support::postgres()
            .read(&ContextName::default(), &[], Position::ZERO, None)
            .await
            .unwrap();
        assert_eq!(read.events.len(), 1);
    }

    #[laravel::test(app = on_postgres)]
    async fn pruning_removes_the_receipts_older_than_the_configured_window(app: Application) {
        let store = app.resolve::<Store>().await;
        let context = ContextName::default();
        store.append(&context, &one_event(Some("old"))).await.unwrap();
        app.travel(2.days());

        lamport::prune_receipts().await.unwrap();

        let again = store.append(&context, &one_event(Some("old"))).await.unwrap();
        assert_eq!(
            again.first,
            Position::new(1),
            "an append whose receipt is gone is made again"
        );
    }

    #[laravel::test(app = on_postgres)]
    async fn pruning_removes_the_snapshots_older_than_the_configured_window(app: Application) {
        let store = app.resolve::<Store>().await;
        let context = ContextName::default();
        store.append(&context, &one_event(None)).await.unwrap();
        let key = lamport::Snapshots::<u32>::version(1).key(&context, "Count", &[]);
        let snapshot = lamport::NewSnapshot {
            key,
            command: lamport::CommandName::new("Count").unwrap(),
            version: 1,
            criteria: Vec::new(),
            head: Position::new(1),
            state: "1".to_owned(),
        };
        store.write_snapshot(&context, &snapshot).await.unwrap();
        app.travel(2.days());

        lamport::prune_snapshots().await.unwrap();

        let read = store.read_from_snapshot(&context, &[], &key, None).await.unwrap();
        assert_eq!(read.snapshot, None);
    }

    mod default_tables {
        lamport::migration!();
    }

    mod billing_tables {
        lamport::migration!("billing");
    }

    fn renamed() -> Application {
        committing_config()
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_env("LAMPORT_CONTEXT", "shop")
            .with_env("LAMPORT_EVENTS_TABLE", "shop_ledger")
            .with_env("LAMPORT_BILLING_TAGS_TABLE", "billing_labels")
            .with_env("LAMPORT_COMMANDS_TABLE", "shop_inbox")
            .with_env("LAMPORT_BILLING_CHECKPOINTS_TABLE", "billing_positions")
            .with_env("LAMPORT_PARKED_TABLE", "shop_waiting")
            .with_env("LAMPORT_BILLING_SNAPSHOTS_TABLE", "billing_shortcuts")
            .with_config(|config, env| {
                config.section_mut::<Lamport>().add_context(env, "billing");
            })
            .create()
    }

    fn on_another_connection() -> Application {
        committing_config()
            .with_providers(|providers| {
                providers.add(LamportServiceProvider);
            })
            .with_env("LAMPORT_CONNECTION", "analytics")
            .create()
    }

    #[laravel::test(app = on_another_connection)]
    async fn the_migration_refuses_a_context_on_another_connection(_app: Application) {
        let mut tx = db::begin().await.unwrap();

        let refused = default_tables::migrate(&mut tx).await.unwrap_err().to_string();

        assert!(
            refused.contains("`analytics`") && refused.contains("create_context_tables"),
            "{refused}"
        );
    }

    #[laravel::test(app = renamed)]
    async fn the_migration_creates_the_tables_the_config_names(_app: Application) {
        let mut tx = db::begin().await.unwrap();
        default_tables::migrate(&mut tx).await.unwrap();
        billing_tables::migrate(&mut tx).await.unwrap();
        let created = tx
            .query(AssertSqlSafe(
                "SELECT table_name::text FROM information_schema.tables \
                 WHERE table_schema = current_schema() AND table_name ~ '^(shop|billing)_' ORDER BY 1",
            ))
            .select_as::<(String,)>()
            .await
            .unwrap();
        tx.rollback().await.unwrap();

        let created: Vec<String> = created.into_iter().map(|(name,)| name).collect();
        assert_eq!(
            created,
            [
                "billing_append_receipts",
                "billing_commands",
                "billing_dead_letters",
                "billing_erasures",
                "billing_events",
                "billing_head",
                "billing_labels",
                "billing_parked",
                "billing_personal",
                "billing_personal_tags",
                "billing_positions",
                "billing_shortcuts",
                "shop_append_receipts",
                "shop_checkpoints",
                "shop_dead_letters",
                "shop_erasures",
                "shop_head",
                "shop_inbox",
                "shop_ledger",
                "shop_personal",
                "shop_personal_tags",
                "shop_snapshots",
                "shop_tags",
                "shop_waiting",
            ]
        );
    }
}
