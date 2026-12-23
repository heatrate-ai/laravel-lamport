//! Lamport's configuration: the store, the default context, and the contexts an application
//! declares.
//!
//! [`LamportServiceProvider`](crate::LamportServiceProvider) sets the [`Lamport`] section from
//! the environment. An application that keeps events in more than one context declares the
//! others in code, in its `with_config` callback, and environment variables then set each
//! declared context's connection and tables.
//!
//! # Examples
//!
//! ```
//! use lamport::LamportServiceProvider;
//! use lamport::config::Lamport;
//!
//! laravel::Application::configure()
//!     .with_providers(|providers| {
//!         providers.add(LamportServiceProvider);
//!     })
//!     .with_config(|config, env| {
//!         config.section_mut::<Lamport>().add_context(env, "billing");
//!     });
//! ```

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use lamport_core::Limits;
use laravel::config::Env;

/// The context commands use unless they name another.
const DEFAULT_CONTEXT: &str = "lamport";

/// How many times a command runs again when its condition fails, unless configured.
const DEFAULT_CONFLICT_RETRIES: u32 = 10;

/// How many events a command folds before it writes a snapshot, unless configured.
const DEFAULT_SNAPSHOT_EVERY: u32 = 100;

/// How many days a snapshot is kept after it was last written, unless configured.
const DEFAULT_SNAPSHOT_WINDOW_DAYS: u64 = 30;

/// How many days append receipts are kept, unless configured.
const DEFAULT_RECEIPT_WINDOW_DAYS: u64 = 7;

/// How long a worker holds a durable command it claimed, in seconds, unless configured.
const DEFAULT_COMMAND_LEASE_SECONDS: u64 = 60;

/// How many attempts a durable command gets before it is dead, unless configured.
const DEFAULT_COMMAND_MAX_ATTEMPTS: u32 = 5;

/// How long a durable command waits after its first failed attempt, in seconds, unless
/// configured; each later failure doubles the wait.
const DEFAULT_COMMAND_BACKOFF_SECONDS: u64 = 10;

/// Seconds in a day, for the receipt window.
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// The engine that keeps the events: in this process, or in `PostgreSQL`.
///
/// `LAMPORT_STORE` reads `memory` or `postgres`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    /// In this process, for tests and development. Events are gone when it exits.
    Memory,
    /// In `PostgreSQL`, with the `database-postgres` feature.
    Postgres,
}

impl FromStr for StoreKind {
    type Err = InvalidStoreKind;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "memory" => Ok(Self::Memory),
            "postgres" => Ok(Self::Postgres),
            _ => Err(InvalidStoreKind),
        }
    }
}

impl fmt::Display for StoreKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Memory => "memory",
            Self::Postgres => "postgres",
        })
    }
}

/// The error of reading a [`StoreKind`] that is neither `memory` nor `postgres`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidStoreKind;

impl fmt::Display for InvalidStoreKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the store must be `memory` or `postgres`")
    }
}

impl std::error::Error for InvalidStoreKind {}

/// Where a context's tables are: a connection and the name of each table.
///
/// The names are checked when the application boots, against the rule for table names: a
/// lowercase letter or an underscore first, then lowercase letters, digits, and underscores.
///
/// Its `Debug` output leaves out [`listen_url`](ContextConfig::listen_url), which can hold a
/// password.
#[derive(Clone, PartialEq, Eq)]
pub struct ContextConfig {
    /// The connection, or `None` for the application's default connection.
    pub connection: Option<String>,
    /// The PostgreSQL URL that queue workers listen on for the context's notifications, instead
    /// of the connection's writer: for a connection that goes through a pooler in transaction
    /// mode, where listening doesn't work, a URL of the database server itself.
    pub listen_url: Option<String>,
    /// The table of events.
    pub events_table: String,
    /// The table of each event's tags.
    pub tags_table: String,
    /// The table of each event's personal tags, on [`connection`](Self::connection) whatever the
    /// [`personal_connection`](Self::personal_connection).
    pub personal_tags_table: String,
    /// The table of append receipts.
    pub append_receipts_table: String,
    /// The table holding the context's head.
    pub head_table: String,
    /// The inbox of durable commands.
    pub commands_table: String,
    /// The table of durable commands that kept failing.
    pub dead_letters_table: String,
    /// The table of event processors' positions.
    pub checkpoints_table: String,
    /// The table of events that event processors could not apply yet.
    pub parked_table: String,
    /// The table of commands' snapshots.
    pub snapshots_table: String,
    /// The table of the personal data of events and durable commands.
    pub personal_table: String,
    /// The table of erased subjects.
    pub erasures_table: String,
    /// The connection of the personal data and erasures tables, or `None` to keep them with
    /// the events. On another connection, personal data can be backed up and kept apart from
    /// the events, at the cost of one more query per read and a write that commits first.
    pub personal_connection: Option<String>,
}

impl fmt::Debug for ContextConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextConfig")
            .field("connection", &self.connection)
            .field("listen_url", &self.listen_url.as_ref().map(|_| "<set>"))
            .field("events_table", &self.events_table)
            .field("tags_table", &self.tags_table)
            .field("personal_tags_table", &self.personal_tags_table)
            .field("append_receipts_table", &self.append_receipts_table)
            .field("head_table", &self.head_table)
            .field("commands_table", &self.commands_table)
            .field("dead_letters_table", &self.dead_letters_table)
            .field("checkpoints_table", &self.checkpoints_table)
            .field("parked_table", &self.parked_table)
            .field("snapshots_table", &self.snapshots_table)
            .field("personal_table", &self.personal_table)
            .field("erasures_table", &self.erasures_table)
            .field("personal_connection", &self.personal_connection)
            .finish()
    }
}

impl ContextConfig {
    /// Reads a context's settings from the variables starting with `prefix`, such as
    /// `<prefix>EVENTS_TABLE`, over the default names `<context>_events` and so on.
    fn from_env(env: &Env, context: &str, prefix: &str) -> Self {
        let table = |variable: &str, suffix: &str| {
            env.get::<String>(&format!("{prefix}{variable}"))
                .unwrap_or_else(|| format!("{context}_{suffix}"))
        };
        Self {
            connection: env.get(&format!("{prefix}CONNECTION")),
            listen_url: env.get(&format!("{prefix}LISTEN_URL")),
            events_table: table("EVENTS_TABLE", "events"),
            tags_table: table("TAGS_TABLE", "tags"),
            personal_tags_table: table("PERSONAL_TAGS_TABLE", "personal_tags"),
            append_receipts_table: table("APPEND_RECEIPTS_TABLE", "append_receipts"),
            head_table: table("HEAD_TABLE", "head"),
            commands_table: table("COMMANDS_TABLE", "commands"),
            dead_letters_table: table("DEAD_LETTERS_TABLE", "dead_letters"),
            checkpoints_table: table("CHECKPOINTS_TABLE", "checkpoints"),
            parked_table: table("PARKED_TABLE", "parked"),
            snapshots_table: table("SNAPSHOTS_TABLE", "snapshots"),
            personal_table: table("PERSONAL_TABLE", "personal"),
            erasures_table: table("ERASURES_TABLE", "erasures"),
            personal_connection: env.get(&format!("{prefix}PERSONAL_CONNECTION")),
        }
    }
}

/// Lamport's config section: the store, the default context, and every declared context.
///
/// [`Lamport::from_env`] reads it, and the fields are public, so an application may change any
/// of them in code. Each context's settings come from variables named after it: the default
/// context reads `LAMPORT_CONNECTION`, `LAMPORT_EVENTS_TABLE`, `LAMPORT_TAGS_TABLE`,
/// `LAMPORT_PERSONAL_TAGS_TABLE`, `LAMPORT_APPEND_RECEIPTS_TABLE`, `LAMPORT_HEAD_TABLE`,
/// `LAMPORT_COMMANDS_TABLE`, `LAMPORT_DEAD_LETTERS_TABLE`, `LAMPORT_CHECKPOINTS_TABLE`,
/// `LAMPORT_PARKED_TABLE`, `LAMPORT_SNAPSHOTS_TABLE`, `LAMPORT_PERSONAL_TABLE`,
/// `LAMPORT_ERASURES_TABLE`, and `LAMPORT_PERSONAL_CONNECTION`; a declared context reads the
/// same names with its own name after `LAMPORT_`, in uppercase with each character other than a
/// letter or digit as `_` (`LAMPORT_EU_SHOP_EVENTS_TABLE` for `eu-shop`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lamport {
    /// The engine that keeps the events (`LAMPORT_STORE`, by default `postgres`).
    pub store: StoreKind,
    /// The context commands use unless they name another (`LAMPORT_CONTEXT`, by default
    /// `lamport`). It must be one of [`contexts`](Lamport::contexts).
    pub default_context: String,
    /// How many times a command runs again when its condition fails
    /// (`LAMPORT_CONFLICT_RETRIES`, by default 10). It waits a moment before each.
    pub conflict_retries: u32,
    /// How long append receipts are kept (`LAMPORT_RECEIPT_WINDOW`, in days, by default 7).
    pub receipt_window: Duration,
    /// How long a worker holds a durable command it claimed before another may claim it again
    /// (`LAMPORT_COMMAND_LEASE`, in seconds, by default 60). Keep it longer than a command runs.
    pub command_lease: Duration,
    /// How many attempts a durable command gets: a failure on the last one makes it dead, with a
    /// dead letter (`LAMPORT_COMMAND_MAX_ATTEMPTS`, by default 5).
    pub command_max_attempts: u32,
    /// How long a durable command waits after its first failed attempt before it runs again;
    /// each later failure doubles the wait (`LAMPORT_COMMAND_BACKOFF`, in seconds, by default 10).
    pub command_backoff: Duration,
    /// How large an event or a durable command may be: the longest payload, in bytes of its JSON
    /// (`LAMPORT_MAX_PAYLOAD_BYTES`, by default 65536), and the most tags of one event
    /// (`LAMPORT_MAX_TAGS`, by default 32). The logged context values kept with a durable command
    /// have the payload's limit too.
    pub limits: Limits,
    /// Whether appends and durable command submissions on PostgreSQL notify the queue workers
    /// that wait for them, when they commit (`LAMPORT_NOTIFY`, by default `true`).
    pub notify: bool,
    /// How many events a command folds past its snapshot, or from the first event, before it
    /// writes a snapshot, unless its decider sets its own threshold (`LAMPORT_SNAPSHOT_EVERY`,
    /// by default 100). Only deciders that opt into snapshots write them.
    pub snapshot_every: u32,
    /// How long a snapshot is kept after it was last written (`LAMPORT_SNAPSHOT_WINDOW`, in days,
    /// by default 30). A snapshot in use is written again as events arrive; one pruned is written
    /// again by the next command that folds enough events.
    pub snapshot_window: Duration,
    /// The declared contexts by name, the default context among them.
    pub contexts: BTreeMap<String, ContextConfig>,
}

impl Lamport {
    /// Reads the store, the default context and its tables, and the other settings from `env`.
    ///
    /// A variable whose value is not valid, such as `LAMPORT_STORE=mongo`, leaves its default in
    /// place and is reported when the application starts.
    #[must_use]
    pub fn from_env(env: &Env) -> Self {
        let default_context = env
            .get::<String>("LAMPORT_CONTEXT")
            .unwrap_or_else(|| DEFAULT_CONTEXT.to_owned());
        let tables = ContextConfig::from_env(env, &default_context, "LAMPORT_");
        let days = env
            .get::<u64>("LAMPORT_RECEIPT_WINDOW")
            .unwrap_or(DEFAULT_RECEIPT_WINDOW_DAYS);
        let limits = Limits::default();
        Self {
            store: env.get("LAMPORT_STORE").unwrap_or(StoreKind::Postgres),
            conflict_retries: env.get("LAMPORT_CONFLICT_RETRIES").unwrap_or(DEFAULT_CONFLICT_RETRIES),
            receipt_window: Duration::from_secs(days.saturating_mul(SECONDS_PER_DAY)),
            command_lease: Duration::from_secs(
                env.get("LAMPORT_COMMAND_LEASE")
                    .unwrap_or(DEFAULT_COMMAND_LEASE_SECONDS),
            ),
            command_max_attempts: env
                .get("LAMPORT_COMMAND_MAX_ATTEMPTS")
                .unwrap_or(DEFAULT_COMMAND_MAX_ATTEMPTS),
            command_backoff: Duration::from_secs(
                env.get("LAMPORT_COMMAND_BACKOFF")
                    .unwrap_or(DEFAULT_COMMAND_BACKOFF_SECONDS),
            ),
            notify: env.get("LAMPORT_NOTIFY").unwrap_or(true),
            snapshot_every: env.get("LAMPORT_SNAPSHOT_EVERY").unwrap_or(DEFAULT_SNAPSHOT_EVERY),
            snapshot_window: Duration::from_secs(
                env.get::<u64>("LAMPORT_SNAPSHOT_WINDOW")
                    .unwrap_or(DEFAULT_SNAPSHOT_WINDOW_DAYS)
                    .saturating_mul(SECONDS_PER_DAY),
            ),
            limits: Limits {
                max_payload_bytes: env.get("LAMPORT_MAX_PAYLOAD_BYTES").unwrap_or(limits.max_payload_bytes),
                max_tags: env.get("LAMPORT_MAX_TAGS").unwrap_or(limits.max_tags),
            },
            contexts: BTreeMap::from([(default_context.clone(), tables)]),
            default_context,
        }
    }

    /// Declares the context `context`, and returns its settings to change in code.
    ///
    /// A new context starts from the default names, `<context>_events` and so on, on the
    /// default connection, overridden by its variables in `env`. Declaring a context again,
    /// the default one included, keeps its settings.
    ///
    /// # Examples
    ///
    /// ```
    /// use laravel::config::Env;
    /// use lamport::config::Lamport;
    ///
    /// let env = Env::from_iter([("LAMPORT_BILLING_CONNECTION", "billing")]);
    /// let mut lamport = Lamport::from_env(&env);
    ///
    /// lamport.add_context(&env, "billing").events_table = "ledger".to_owned();
    ///
    /// assert_eq!(lamport.contexts["billing"].connection.as_deref(), Some("billing"));
    /// assert_eq!(lamport.contexts["billing"].tags_table, "billing_tags");
    /// ```
    pub fn add_context(&mut self, env: &Env, context: &str) -> &mut ContextConfig {
        self.contexts
            .entry(context.to_owned())
            .or_insert_with(|| ContextConfig::from_env(env, context, &variable_prefix(context)))
    }
}

/// Returns the prefix of a declared context's variables: `LAMPORT_EU_SHOP_` for `eu-shop`.
fn variable_prefix(context: &str) -> String {
    let name: String = context
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("LAMPORT_{name}_")
}
