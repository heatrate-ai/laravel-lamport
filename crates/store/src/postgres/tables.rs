//! The tables a context keeps its events in, and the migration that creates them.

use std::fmt;

use lamport_core::{ContextName, Error, Result};
use laravel::db::{AssertSqlSafe, Transaction};

/// The most bytes PostgreSQL keeps of an identifier.
const MAX_TABLE_NAME_BYTES: usize = 63;

/// The name of one of a context's tables, checked so that it is safe to put in SQL.
///
/// A table name starts with a lowercase letter or an underscore, holds only lowercase letters,
/// digits, and underscores, and has at most 63 bytes, the most `PostgreSQL` keeps.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TableName(String);

impl TableName {
    /// Returns the table name `value`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if `value` breaks the rule for table names.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        let mut bytes = value.bytes();
        let starts_well = bytes
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first == b'_');
        let continues_well = bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
        if !(starts_well && continues_well) {
            return Err(Error::Invalid(format!(
                "a table name must start with a lowercase letter or an underscore and hold only \
                 lowercase letters, digits, and underscores, not `{value}`"
            )));
        }
        if value.len() > MAX_TABLE_NAME_BYTES {
            return Err(Error::Invalid(format!(
                "a table name must be at most {MAX_TABLE_NAME_BYTES} bytes, not {}",
                value.len()
            )));
        }
        Ok(Self(value))
    }

    /// Returns the table name as a string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TableName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a context keeps its events: a database connection and the names of its tables.
///
/// Each context has tables of its own, and no table names a context. [`ContextTables::new`]
/// gives the default names, `<context>_events` and so on; an application that renames a table
/// sets its field.
///
/// # Examples
///
/// ```
/// use lamport::{ContextName, ContextTables, TableName};
///
/// let billing = ContextName::new("billing")?;
/// let tables = ContextTables {
///     events: TableName::new("ledger")?,
///     ..ContextTables::new(&billing)?
/// };
///
/// assert_eq!(tables.events.as_str(), "ledger");
/// assert_eq!(tables.tags.as_str(), "billing_tags");
/// # Ok::<(), lamport::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextTables {
    /// The database connection the tables are on. `None` is the application's default connection.
    pub connection: Option<String>,
    /// The events, one row per position.
    pub events: TableName,
    /// Each event's tags, one row per tag, which criteria are answered from.
    pub tags: TableName,
    /// Each event's personal tags, one row per tag and subject, which criteria naming one are
    /// answered from. Erasing a subject deletes its rows. It is always on
    /// [`connection`](Self::connection), and stays empty without the feature `personal-tags`.
    pub personal_tags: TableName,
    /// The receipts of appends made under an identifier, one row per actor and identifier.
    pub append_receipts: TableName,
    /// One row: the position the next event gets, locked by each append.
    pub head: TableName,
    /// The inbox of durable commands, one row per actor and idempotency key.
    pub commands: TableName,
    /// The durable commands that kept failing, one row per command.
    pub dead_letters: TableName,
    /// Each event processor's position in the context, one row per processor. A read model on
    /// this connection commits with its checkpoint, so it updates exactly once.
    pub checkpoints: TableName,
    /// The events a processor could not apply, and those waiting behind them, one row per
    /// processor and position. An event stays in the events table; here is only its position.
    pub parked: TableName,
    /// Commands' snapshots, one row per key: a state and the head it was folded up to.
    pub snapshots: TableName,
    /// The personal data of events and durable commands, one row per event or command and
    /// subject, found by the reference each keeps. An erased subject's row keeps the reference
    /// without the data.
    pub personal: TableName,
    /// The erased subjects, one row per subject, with when each was erased.
    pub erasures: TableName,
    /// The database connection of [`personal`](Self::personal) and
    /// [`erasures`](Self::erasures), when it is not [`connection`](Self::connection). `None`
    /// keeps them with the events, where an append writes its personal data in its own
    /// transaction and a read joins it. On another connection, an append writes the personal
    /// data first and commits it, a read fetches it in one more query, and
    /// [`Store::prune_personal`](crate::Store::prune_personal) removes what no event refers to.
    pub personal_connection: Option<String>,
}

impl ContextTables {
    /// Returns the default tables of `context`, on the default connection: `<context>_events`,
    /// `<context>_tags`, `<context>_personal_tags`, `<context>_append_receipts`, `<context>_head`,
    /// `<context>_commands`,
    /// `<context>_dead_letters`, `<context>_checkpoints`, `<context>_parked`,
    /// `<context>_snapshots`, `<context>_personal`, and `<context>_erasures`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] if a default name breaks the rule for table names, as it does
    /// when the context's name has an uppercase letter or is too long. Name the tables then.
    pub fn new(context: &ContextName) -> Result<Self> {
        let table = |suffix: &str| TableName::new(format!("{context}_{suffix}"));
        Ok(Self {
            connection: None,
            events: table("events")?,
            tags: table("tags")?,
            // The longest suffix first, so a name too long is refused with the length it needs.
            append_receipts: table("append_receipts")?,
            personal_tags: table("personal_tags")?,
            head: table("head")?,
            commands: table("commands")?,
            dead_letters: table("dead_letters")?,
            checkpoints: table("checkpoints")?,
            parked: table("parked")?,
            snapshots: table("snapshots")?,
            personal: table("personal")?,
            erasures: table("erasures")?,
            personal_connection: None,
        })
    }

    /// Returns each table name, events first, with the connection it is on: `None` for the
    /// default one.
    pub(crate) fn names(&self) -> impl Iterator<Item = (Option<&String>, &TableName)> {
        let personal = self.personal_apart().or(self.connection.as_ref());
        let events = self.events_tables().map(|table| (self.connection.as_ref(), table));
        events
            .into_iter()
            .chain(self.personal_tables().map(|table| (personal, table)))
    }

    /// Returns the connection of the personal data, if it is not the events' one.
    pub(crate) fn personal_apart(&self) -> Option<&String> {
        self.personal_connection
            .as_ref()
            .filter(|personal| Some(*personal) != self.connection.as_ref())
    }

    /// Returns the tables on the events' connection, events first.
    fn on_events_connection(&self) -> impl Iterator<Item = &TableName> {
        let personal = match self.personal_apart() {
            Some(_) => None,
            None => Some(self.personal_tables()),
        };
        self.events_tables().into_iter().chain(personal.into_iter().flatten())
    }

    /// Returns the table names, events first.
    fn all(&self) -> impl Iterator<Item = &TableName> {
        self.events_tables().into_iter().chain(self.personal_tables())
    }

    /// Returns the tables of personal data.
    fn personal_tables(&self) -> [&TableName; 2] {
        [&self.personal, &self.erasures]
    }

    /// Returns the tables that are always on the events' connection, events first.
    fn events_tables(&self) -> [&TableName; 10] {
        [
            &self.events,
            &self.tags,
            &self.personal_tags,
            &self.append_receipts,
            &self.head,
            &self.commands,
            &self.dead_letters,
            &self.checkpoints,
            &self.parked,
            &self.snapshots,
        ]
    }

    /// Checks that no two tables share a name; the fields are public, so a caller can break it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] naming a table used twice.
    fn check_distinct(&self) -> Result<()> {
        let all: Vec<&TableName> = self.all().collect();
        for (index, table) in all.iter().enumerate() {
            if all.iter().skip(index + 1).any(|other| other == table) {
                return Err(Error::Invalid(format!(
                    "a context's tables need names of their own; `{table}` is used twice"
                )));
            }
        }
        Ok(())
    }
}

/// Creates a context's tables, as the [`migration!`] macro does under their default names.
///
/// Call it from a migration of your own when you rename a context's tables. It runs on the
/// migration's connection, whatever [`ContextTables::connection`] says. With a
/// [`personal_connection`](ContextTables::personal_connection) of their own, the tables of
/// personal data are left out: create them on that connection with [`create_personal_tables`].
///
/// # Errors
///
/// Returns an error if two of the tables have the same name, or if the database refuses a
/// statement, such as when a table already exists.
///
/// [`migration!`]: https://docs.rs/laravel-lamport/latest/lamport/macro.migration.html
pub async fn create_context_tables(tx: &mut Transaction<'_>, tables: &ContextTables) -> laravel::Result<()> {
    for statement in create_statements(tables)? {
        tx.query(AssertSqlSafe(statement)).statement().await?;
    }
    Ok(())
}

/// Returns the statements [`create_context_tables`] runs, in order.
///
/// The package's test of its tables reads them here, to compare them with the file that holds
/// the tables of a version.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if two of the tables have the same name.
#[doc(hidden)]
pub fn create_statements(tables: &ContextTables) -> Result<Vec<String>> {
    tables.check_distinct()?;
    let ContextTables {
        events,
        tags,
        append_receipts,
        head,
        ..
    } = tables;
    // Names are checked, so quoting them is enough. PostgreSQL names the indexes and keys,
    // avoiding names other contexts' tables already use.
    let statements = [
        format!(
            r#"CREATE TABLE "{head}" (
                single boolean PRIMARY KEY DEFAULT true CHECK (single),
                next_position bigint NOT NULL CHECK (next_position >= 0)
            )"#
        ),
        format!(r#"INSERT INTO "{head}" (next_position) VALUES (0)"#),
        format!(
            r#"CREATE TABLE "{events}" (
                position bigint PRIMARY KEY,
                name text NOT NULL,
                payload json NOT NULL,
                tags jsonb NOT NULL,
                actor text,
                correlation text,
                causation text,
                causation_id bigint,
                trace text,
                recorded_at timestamptz NOT NULL,
                reference uuid
            )"#
        ),
        format!(r#"CREATE INDEX ON "{events}" (name, position)"#),
        // What pruning personal data kept on another connection looks events up by.
        format!(r#"CREATE INDEX ON "{events}" (reference) WHERE reference IS NOT NULL"#),
        format!(
            r#"CREATE TABLE "{tags}" (
                key text NOT NULL,
                value text NOT NULL,
                position bigint NOT NULL,
                PRIMARY KEY (key, value, position)
            )"#
        ),
        // The receipts, found by actor and identifier. Anonymous appends have no actor, which a
        // primary key can't hold, so `id` is the key logical replication needs to prune rows.
        format!(
            r#"CREATE TABLE "{append_receipts}" (
                id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                actor text,
                append_id text NOT NULL,
                first_position bigint NOT NULL,
                next_position bigint NOT NULL,
                written_at timestamptz NOT NULL,
                UNIQUE NULLS NOT DISTINCT (actor, append_id)
            )"#
        ),
        format!(r#"CREATE INDEX ON "{append_receipts}" (written_at)"#),
    ];
    Ok(statements
        .into_iter()
        .chain(personal_tags_table(&tables.personal_tags))
        .chain(inbox_tables(&tables.commands, &tables.dead_letters))
        .chain(processor_tables(&tables.checkpoints, &tables.parked))
        .chain(snapshot_tables(&tables.snapshots))
        .chain(beside_the_events(tables))
        .collect())
}

/// Returns the statements that create the tables of personal data, if they are on the events'
/// connection.
fn beside_the_events(tables: &ContextTables) -> impl Iterator<Item = String> {
    let beside = tables.personal_apart().is_none();
    beside
        .then(|| personal_tables(&tables.personal, &tables.erasures))
        .into_iter()
        .flatten()
}

/// Returns the statements that create the table of events' personal tags.
fn personal_tags_table(personal_tags: &TableName) -> [String; 2] {
    [
        // The subject is part of the key, so a value two subjects of one event share stays until
        // both are erased.
        format!(
            r#"CREATE TABLE "{personal_tags}" (
                key text NOT NULL,
                value text NOT NULL,
                position bigint NOT NULL,
                subject_key text NOT NULL,
                subject_value text NOT NULL,
                PRIMARY KEY (key, value, position, subject_key, subject_value)
            )"#
        ),
        // What erasing a subject finds its rows by.
        format!(r#"CREATE INDEX ON "{personal_tags}" (subject_key, subject_value)"#),
    ]
}

/// Returns the statements that create the tables of a context's event processors.
fn processor_tables(checkpoints: &TableName, parked: &TableName) -> [String; 2] {
    [
        // Each processor's position: the first event it has not applied yet.
        format!(
            r#"CREATE TABLE "{checkpoints}" (
                processor text PRIMARY KEY,
                position bigint NOT NULL CHECK (position >= 0)
            )"#
        ),
        // The events each processor has set aside, with the tag it parks by and the event's values
        // of it. One that failed has its attempts, its last error, and when it is tried again; one
        // waiting behind it has none of them.
        format!(
            r#"CREATE TABLE "{parked}" (
                processor text NOT NULL,
                position bigint NOT NULL CHECK (position >= 0),
                tag_key text NOT NULL,
                tag_values text[] NOT NULL CHECK (cardinality(tag_values) > 0),
                attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
                error text,
                retry_at timestamptz,
                PRIMARY KEY (processor, position),
                CHECK ((attempts > 0) = (error IS NOT NULL) AND (error IS NULL) = (retry_at IS NULL))
            )"#
        ),
    ]
}

/// Returns the statements that create the table of commands' snapshots.
fn snapshot_tables(snapshots: &TableName) -> [String; 2] {
    [
        // One snapshot per key: the SHA-256 of the context, command, version, and criteria. The
        // criteria are kept as `[{"names": [..], "tags": [[key, value], ..]}, ..]`, so the
        // snapshots that mention a tag can be found; `written_at` is what pruning reads.
        format!(
            r#"CREATE TABLE "{snapshots}" (
                key bytea PRIMARY KEY CHECK (octet_length(key) = 32),
                command text NOT NULL,
                version bigint NOT NULL CHECK (version >= 0),
                criteria jsonb NOT NULL,
                head bigint NOT NULL CHECK (head >= 0),
                state json NOT NULL,
                written_at timestamptz NOT NULL
            )"#
        ),
        format!(r#"CREATE INDEX ON "{snapshots}" (written_at)"#),
    ]
}

/// Returns the statements that create the inbox of durable commands and its dead letters.
fn inbox_tables(commands: &TableName, dead_letters: &TableName) -> [String; 5] {
    [
        // The inbox of durable commands: one row per actor and idempotency key, claimed by a lease
        // (`locked_until`) and fenced on `claims`, which a retry never resets. Anonymous requests
        // have no actor and share their keys, which needs `NULLS NOT DISTINCT`.
        format!(
            r#"CREATE TABLE "{commands}" (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            actor text,
            idempotency_key text NOT NULL,
            name text NOT NULL,
            payload json NOT NULL,
            correlation text,
            log_context json NOT NULL,
            trace text,
            trace_state text,
            status text NOT NULL CHECK (status IN ('pending', 'done', 'rejected', 'dead')),
            attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
            claims integer NOT NULL DEFAULT 0 CHECK (claims >= 0),
            available_at timestamptz NOT NULL,
            locked_until timestamptz,
            last_error text,
            result json,
            created_at timestamptz NOT NULL,
            updated_at timestamptz NOT NULL,
            reference uuid,
            UNIQUE NULLS NOT DISTINCT (actor, idempotency_key)
        )"#
        ),
        // What pruning personal data kept on another connection looks commands up by.
        format!(r#"CREATE INDEX ON "{commands}" (reference) WHERE reference IS NOT NULL"#),
        // What a claim scans: the pending commands, in the order they become available.
        format!(r#"CREATE INDEX ON "{commands}" (available_at, id) WHERE status = 'pending'"#),
        // What pruning scans: the finished commands, in the order they finished.
        format!(r#"CREATE INDEX ON "{commands}" (updated_at) WHERE status IN ('done', 'rejected')"#),
        format!(
            r#"CREATE TABLE "{dead_letters}" (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            command_id bigint NOT NULL UNIQUE REFERENCES "{commands}" (id) ON DELETE CASCADE,
            attempts integer NOT NULL CHECK (attempts >= 0),
            error text NOT NULL,
            failed_at timestamptz NOT NULL
        )"#
        ),
    ]
}

/// Returns the statements that create the tables of the personal data of events and commands.
fn personal_tables(personal: &TableName, erasures: &TableName) -> [String; 3] {
    [
        // One row per event and subject, under the reference the event keeps, a UUID ordered by
        // time so the key's index grows at its end. Erasing a subject clears its rows' fields,
        // so a read tells erased data from data that is lost.
        format!(
            r#"CREATE TABLE "{personal}" (
                reference uuid NOT NULL,
                subject_key text NOT NULL,
                subject_value text NOT NULL,
                fields json,
                written_at timestamptz NOT NULL,
                PRIMARY KEY (reference, subject_key)
            )"#
        ),
        format!(r#"CREATE INDEX ON "{personal}" (subject_key, subject_value)"#),
        // One row per subject whose data was erased, with when; `announced_at` stays null until
        // the erasure's event is appended, so an erase that stopped in between finishes the next
        // time.
        format!(
            r#"CREATE TABLE "{erasures}" (
                subject_key text NOT NULL,
                subject_value text NOT NULL,
                erased_at timestamptz NOT NULL,
                announced_at timestamptz,
                PRIMARY KEY (subject_key, subject_value)
            )"#
        ),
    ]
}

/// Creates the tables of a context's personal data kept on a connection of its own.
///
/// Call it in a transaction on the
/// [`personal_connection`](ContextTables::personal_connection), since [`create_context_tables`]
/// leaves these tables out when the personal data has a connection of its own. It creates them on
/// the transaction's connection, whatever `tables` says.
///
/// # Examples
///
/// A migration runs on the default connection, so it opens the other one itself:
///
/// ```no_run
/// use lamport::{ContextName, ContextTables};
/// use laravel::db::{self, Transaction};
///
/// pub async fn migrate(_tx: &mut Transaction<'_>) -> laravel::Result<()> {
///     let tables = ContextTables::new(&ContextName::default())?;
///     db::connection("personal")?
///         .transaction(async |tx| lamport::create_personal_tables(tx, &tables).await)
///         .await
/// }
/// ```
///
/// # Errors
///
/// Returns an error if the database refuses a statement, such as when a table already exists.
pub async fn create_personal_tables(tx: &mut Transaction<'_>, tables: &ContextTables) -> laravel::Result<()> {
    for statement in create_personal_statements(tables) {
        tx.query(AssertSqlSafe(statement)).statement().await?;
    }
    Ok(())
}

/// Returns the statements [`create_personal_tables`] runs, in order, for the package's test of
/// its tables.
#[doc(hidden)]
#[must_use]
pub fn create_personal_statements(tables: &ContextTables) -> Vec<String> {
    personal_tables(&tables.personal, &tables.erasures).into()
}

/// Drops a context's tables, those that exist.
///
/// Use it in a test that created a context's tables with [`create_context_tables`], to remove
/// them again. It runs on the transaction's connection, and leaves out the tables of personal
/// data kept on a connection of their own, which [`drop_personal_tables`] drops.
///
/// # Errors
///
/// Returns an error if the database refuses the statement.
pub async fn drop_context_tables(tx: &mut Transaction<'_>, tables: &ContextTables) -> laravel::Result<()> {
    // Dead letters reference commands, and dropping them together drops the reference too.
    drop_tables(tx, tables.on_events_connection()).await
}

/// Drops the tables of a context's personal data, those that exist.
///
/// Use it in a test that created them with [`create_personal_tables`], to remove them again. It
/// runs on the transaction's connection.
///
/// # Errors
///
/// Returns an error if the database refuses the statement.
pub async fn drop_personal_tables(tx: &mut Transaction<'_>, tables: &ContextTables) -> laravel::Result<()> {
    drop_tables(tx, tables.personal_tables().into_iter()).await
}

/// Drops `tables`, those that exist, in one statement.
///
/// # Errors
///
/// Returns an error if the database refuses the statement.
async fn drop_tables(tx: &mut Transaction<'_>, tables: impl Iterator<Item = &TableName>) -> laravel::Result<()> {
    // Names are checked, so quoting them is enough.
    let names: Vec<String> = tables.map(|table| format!(r#""{table}""#)).collect();
    tx.query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {}", names.join(", "))))
        .statement()
        .await?;
    Ok(())
}
