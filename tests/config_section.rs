//! `Lamport`, the config section: what the environment sets, and what code declares.

use std::collections::BTreeMap;
use std::time::Duration;

use lamport::Limits;
use lamport::config::{ContextConfig, Lamport, StoreKind};
use laravel::config::Env;

const DAY: Duration = Duration::from_hours(24);

/// Returns a context's settings under the default names, on the default connection.
fn defaults(context: &str) -> ContextConfig {
    ContextConfig {
        connection: None,
        listen_url: None,
        events_table: format!("{context}_events"),
        tags_table: format!("{context}_tags"),
        personal_tags_table: format!("{context}_personal_tags"),
        append_receipts_table: format!("{context}_append_receipts"),
        head_table: format!("{context}_head"),
        commands_table: format!("{context}_commands"),
        dead_letters_table: format!("{context}_dead_letters"),
        checkpoints_table: format!("{context}_checkpoints"),
        parked_table: format!("{context}_parked"),
        snapshots_table: format!("{context}_snapshots"),
        personal_table: format!("{context}_personal"),
        erasures_table: format!("{context}_erasures"),
        personal_connection: None,
    }
}

#[test]
fn by_default_one_context_named_lamport_keeps_its_events_in_postgres() {
    let env = Env::default();

    assert_eq!(
        Lamport::from_env(&env),
        Lamport {
            store: StoreKind::Postgres,
            default_context: "lamport".to_owned(),
            conflict_retries: 10,
            receipt_window: 7 * DAY,
            command_lease: Duration::from_secs(60),
            command_max_attempts: 5,
            command_backoff: Duration::from_secs(10),
            limits: Limits {
                max_payload_bytes: 65_536,
                max_tags: 32,
            },
            notify: true,
            snapshot_every: 100,
            snapshot_window: 30 * DAY,
            contexts: BTreeMap::from([("lamport".to_owned(), defaults("lamport"))]),
        }
    );
}

#[test]
fn the_environment_sets_the_store_and_the_default_context() {
    let env = Env::from_iter([
        ("LAMPORT_STORE", "memory"),
        ("LAMPORT_CONTEXT", "shop"),
        ("LAMPORT_CONNECTION", "reporting"),
        ("LAMPORT_EVENTS_TABLE", "shop_ledger"),
        ("LAMPORT_COMMANDS_TABLE", "shop_inbox"),
        ("LAMPORT_CHECKPOINTS_TABLE", "shop_positions"),
        ("LAMPORT_PARKED_TABLE", "shop_waiting"),
        ("LAMPORT_SNAPSHOTS_TABLE", "shop_shortcuts"),
        ("LAMPORT_PERSONAL_TABLE", "shop_people"),
        ("LAMPORT_PERSONAL_TAGS_TABLE", "shop_addresses"),
        ("LAMPORT_ERASURES_TABLE", "shop_forgotten"),
        ("LAMPORT_PERSONAL_CONNECTION", "vault"),
        ("LAMPORT_CONFLICT_RETRIES", "5"),
        ("LAMPORT_RECEIPT_WINDOW", "30"),
        ("LAMPORT_COMMAND_LEASE", "300"),
        ("LAMPORT_COMMAND_MAX_ATTEMPTS", "8"),
        ("LAMPORT_COMMAND_BACKOFF", "2"),
        ("LAMPORT_MAX_PAYLOAD_BYTES", "1024"),
        ("LAMPORT_MAX_TAGS", "4"),
        ("LAMPORT_NOTIFY", "false"),
        ("LAMPORT_SNAPSHOT_EVERY", "500"),
        ("LAMPORT_SNAPSHOT_WINDOW", "7"),
    ]);

    let lamport = Lamport::from_env(&env);

    assert_eq!(
        lamport,
        Lamport {
            store: StoreKind::Memory,
            default_context: "shop".to_owned(),
            conflict_retries: 5,
            receipt_window: 30 * DAY,
            command_lease: Duration::from_secs(300),
            command_max_attempts: 8,
            command_backoff: Duration::from_secs(2),
            limits: Limits {
                max_payload_bytes: 1024,
                max_tags: 4,
            },
            notify: false,
            snapshot_every: 500,
            snapshot_window: 7 * DAY,
            contexts: BTreeMap::from([(
                "shop".to_owned(),
                ContextConfig {
                    connection: Some("reporting".to_owned()),
                    events_table: "shop_ledger".to_owned(),
                    commands_table: "shop_inbox".to_owned(),
                    checkpoints_table: "shop_positions".to_owned(),
                    parked_table: "shop_waiting".to_owned(),
                    snapshots_table: "shop_shortcuts".to_owned(),
                    personal_table: "shop_people".to_owned(),
                    personal_tags_table: "shop_addresses".to_owned(),
                    erasures_table: "shop_forgotten".to_owned(),
                    personal_connection: Some("vault".to_owned()),
                    ..defaults("shop")
                },
            )]),
        }
    );
    env.validate().unwrap();
}

#[test]
fn a_declared_context_takes_the_default_names_and_its_own_variables() {
    let env = Env::from_iter([
        ("LAMPORT_EVENTS_TABLE", "ledger"),
        ("LAMPORT_BILLING_CONNECTION", "billing"),
        ("LAMPORT_BILLING_LISTEN_URL", "postgres://app:s3cret-listen@db/billing"),
        ("LAMPORT_BILLING_HEAD_TABLE", "billing_position"),
        ("LAMPORT_BILLING_DEAD_LETTERS_TABLE", "billing_failed"),
        ("LAMPORT_EU_SHOP_TAGS_TABLE", "eu_shop_labels"),
    ]);
    let mut lamport = Lamport::from_env(&env);

    lamport.add_context(&env, "billing");
    lamport.add_context(&env, "eu-shop");

    assert_eq!(
        lamport.contexts,
        BTreeMap::from([
            (
                "billing".to_owned(),
                ContextConfig {
                    connection: Some("billing".to_owned()),
                    listen_url: Some("postgres://app:s3cret-listen@db/billing".to_owned()),
                    head_table: "billing_position".to_owned(),
                    dead_letters_table: "billing_failed".to_owned(),
                    ..defaults("billing")
                }
            ),
            (
                "eu-shop".to_owned(),
                ContextConfig {
                    tags_table: "eu_shop_labels".to_owned(),
                    ..defaults("eu-shop")
                }
            ),
            (
                "lamport".to_owned(),
                ContextConfig {
                    events_table: "ledger".to_owned(),
                    ..defaults("lamport")
                }
            ),
        ])
    );
    // The URL can hold a password, so `Debug` shows only that it is set.
    let shown = format!("{lamport:?}");
    assert!(shown.contains(r#"listen_url: Some("<set>")"#), "{shown}");
    assert!(!shown.contains("s3cret-listen"), "{shown}");
}

#[test]
fn declaring_a_context_again_keeps_its_settings() {
    let env = Env::default();
    let mut lamport = Lamport::from_env(&env);

    lamport.add_context(&env, "billing").events_table = "ledger".to_owned();
    lamport.add_context(&env, "billing");
    lamport.add_context(&env, "lamport");

    assert_eq!(lamport.contexts["billing"].events_table, "ledger");
    assert_eq!(lamport.contexts["lamport"], defaults("lamport"));
}

#[test]
fn a_value_that_is_not_valid_stops_the_application() {
    let env = Env::from_iter([("LAMPORT_STORE", "mongo"), ("LAMPORT_RECEIPT_WINDOW", "a week")]);

    let lamport = Lamport::from_env(&env);

    assert_eq!((lamport.store, lamport.receipt_window), (StoreKind::Postgres, 7 * DAY));
    let message = env.validate().unwrap_err().to_string();
    assert!(
        message
            .contains("`LAMPORT_STORE` is set to `mongo`, which is invalid: the store must be `memory` or `postgres`"),
        "{message}"
    );
    assert!(
        message.contains("`LAMPORT_RECEIPT_WINDOW` is set to `a week`"),
        "{message}"
    );
}
