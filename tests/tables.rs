//! A context's tables: their names, and the migration that creates them.

use lamport::{ContextName, ContextTables, Error, TableName};

fn context(name: &str) -> ContextName {
    ContextName::new(name).unwrap()
}

fn names(tables: &ContextTables) -> [&str; 12] {
    [
        tables.events.as_str(),
        tables.tags.as_str(),
        tables.personal_tags.as_str(),
        tables.append_receipts.as_str(),
        tables.head.as_str(),
        tables.commands.as_str(),
        tables.dead_letters.as_str(),
        tables.checkpoints.as_str(),
        tables.parked.as_str(),
        tables.snapshots.as_str(),
        tables.personal.as_str(),
        tables.erasures.as_str(),
    ]
}

#[test]
fn a_contexts_tables_are_named_after_it_on_the_default_connection() {
    let billing = ContextTables::new(&context("billing")).unwrap();

    assert_eq!(
        names(&billing),
        [
            "billing_events",
            "billing_tags",
            "billing_personal_tags",
            "billing_append_receipts",
            "billing_head",
            "billing_commands",
            "billing_dead_letters",
            "billing_checkpoints",
            "billing_parked",
            "billing_snapshots",
            "billing_personal",
            "billing_erasures"
        ]
    );
    assert_eq!(billing.connection, None);
    assert_eq!(
        names(&ContextTables::new(&ContextName::default()).unwrap()),
        [
            "lamport_events",
            "lamport_tags",
            "lamport_personal_tags",
            "lamport_append_receipts",
            "lamport_head",
            "lamport_commands",
            "lamport_dead_letters",
            "lamport_checkpoints",
            "lamport_parked",
            "lamport_snapshots",
            "lamport_personal",
            "lamport_erasures"
        ]
    );
}

#[test]
fn table_names_are_safe_to_put_in_sql() {
    let refused = |name: &str| {
        Err(Error::Invalid(format!(
            "a table name must start with a lowercase letter or an underscore and hold only \
             lowercase letters, digits, and underscores, not `{name}`"
        )))
    };
    for name in ["Events", "1events", "bill-ing", "events\"; drop table x; --", ""] {
        assert_eq!(TableName::new(name), refused(name));
    }
    assert_eq!(
        TableName::new("e".repeat(64)),
        Err(Error::Invalid(
            "a table name must be at most 63 bytes, not 64".to_owned()
        ))
    );
    TableName::new("_e".repeat(31) + "9").unwrap();
}

#[test]
fn a_context_whose_name_makes_no_table_name_must_name_its_tables() {
    assert_eq!(
        ContextTables::new(&context("Billing")),
        Err(Error::Invalid(
            "a table name must start with a lowercase letter or an underscore and hold only \
             lowercase letters, digits, and underscores, not `Billing_events`"
                .to_owned()
        ))
    );
    let long = "b".repeat(50);
    assert_eq!(
        ContextTables::new(&context(&long)),
        Err(Error::Invalid(
            "a table name must be at most 63 bytes, not 66".to_owned()
        ))
    );
}

/// The tables of a context as this version creates them, under the default context's names.
const TABLES: &str = include_str!("schema/0.1.sql");

/// What the tables' file starts with.
const HEADING: &str = "\
-- The tables of a context, under the default context's names, as this version creates them.
-- Each published minor version keeps its file. The test that compares this one with
-- `create_context_tables` writes it when LAMPORT_WRITE_TABLES is set. Once the version is
-- published, a change here also needs an upgrade: see UPGRADE.md.
";

/// Returns `statement` as the file holds it: its lines without the code's indentation, those
/// between its first and its last indented by four spaces, and a semicolon at its end.
fn laid_out(statement: &str) -> String {
    let lines: Vec<&str> = statement.lines().map(str::trim).collect();
    let last = lines.len() - 1;
    let lines = lines.iter().enumerate().map(|(at, line)| {
        let inside = at != 0 && !(at == last && line.starts_with(')'));
        format!("{}{line}", if inside { "    " } else { "" })
    });
    format!("{};\n", lines.collect::<Vec<_>>().join("\n"))
}

/// Returns the file of the statements that create `tables`, personal data's last.
fn file_of(tables: &ContextTables) -> String {
    let (context, personal) = lamport::__create_statements(tables).unwrap();
    let statements = context.iter().chain(&personal).map(|statement| laid_out(statement));
    format!("{HEADING}\n{}", statements.collect::<Vec<_>>().join("\n"))
}

/// With `LAMPORT_WRITE_TABLES` set it writes the file first, for a commit that changes the tables
/// on purpose.
#[test]
fn the_tables_file_holds_every_statement_that_creates_a_contexts_tables() {
    let written = file_of(&ContextTables::new(&ContextName::default()).unwrap());
    if std::env::var_os("LAMPORT_WRITE_TABLES").is_some() {
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/schema/0.1.sql"), &written).unwrap();
        return;
    }

    assert_eq!(
        written, TABLES,
        "the tables changed: if that is meant, run this test again with LAMPORT_WRITE_TABLES=1, and \
         commit the file"
    );
}

#[test]
fn personal_data_on_a_connection_of_its_own_gets_the_same_statements_in_two_parts() {
    let apart = ContextTables {
        personal_connection: Some("vault".to_owned()),
        ..ContextTables::new(&ContextName::default()).unwrap()
    };

    let (context, personal) = lamport::__create_statements(&apart).unwrap();

    assert_eq!(file_of(&apart), TABLES);
    assert_eq!((context.len(), personal.len()), (19, 3));
}

mod slow {
    use lamport::{Append, ContextName, ContextTables, Error, Position, Store};
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;

    async fn tables_like(pattern: &str) -> Vec<String> {
        db::query!(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = current_schema() AND table_name LIKE {pattern} ORDER BY table_name"
        )
        .select_as::<String>()
        .await
        .unwrap()
    }

    async fn head(table: &str) -> Vec<i64> {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe(format!("SELECT next_position FROM {table}")))
            .select_as::<i64>()
            .await
            .unwrap()
    }

    #[laravel::test(app = crate::support::create)]
    async fn the_migration_creates_each_contexts_tables_apart(_app: Application) {
        assert_eq!(
            tables_like("lamport\\_%").await,
            [
                "lamport_append_receipts",
                "lamport_checkpoints",
                "lamport_commands",
                "lamport_dead_letters",
                "lamport_erasures",
                "lamport_events",
                "lamport_head",
                "lamport_parked",
                "lamport_personal",
                "lamport_personal_tags",
                "lamport_snapshots",
                "lamport_tags"
            ]
        );
        assert_eq!(
            tables_like("billing\\_%").await,
            [
                "billing_append_receipts",
                "billing_checkpoints",
                "billing_commands",
                "billing_dead_letters",
                "billing_erasures",
                "billing_events",
                "billing_head",
                "billing_parked",
                "billing_personal",
                "billing_personal_tags",
                "billing_snapshots",
                "billing_tags"
            ]
        );
        assert_eq!(head("lamport_head").await, [0]);
        assert_eq!(head("billing_head").await, [0]);
    }

    async fn columns(table: &str) -> Vec<String> {
        db::query!(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = current_schema() AND table_name = {table} ORDER BY ordinal_position"
        )
        .select_as::<String>()
        .await
        .unwrap()
    }

    #[laravel::test(app = crate::support::create)]
    async fn an_event_is_stored_with_its_metadata(_app: Application) {
        assert_eq!(
            columns("lamport_events").await,
            [
                "position",
                "name",
                "payload",
                "tags",
                "actor",
                "correlation",
                "causation",
                "causation_id",
                "trace",
                "recorded_at",
                "reference"
            ]
        );
    }

    #[laravel::test(app = crate::support::create)]
    async fn the_inbox_holds_each_command_by_its_key_with_its_status_and_lease(_app: Application) {
        assert_eq!(
            columns("lamport_commands").await,
            [
                "id",
                "actor",
                "idempotency_key",
                "name",
                "payload",
                "correlation",
                "log_context",
                "trace",
                "trace_state",
                "status",
                "attempts",
                "claims",
                "available_at",
                "locked_until",
                "last_error",
                "result",
                "created_at",
                "updated_at",
                "reference"
            ]
        );
        assert_eq!(
            columns("lamport_dead_letters").await,
            ["id", "command_id", "attempts", "error", "failed_at"]
        );
    }

    #[laravel::test(app = crate::support::create)]
    async fn the_receipts_take_each_actors_append_id_once(_app: Application) {
        let insert = |actor: &str, id: &str| {
            format!(
                "INSERT INTO lamport_append_receipts (actor, append_id, first_position, next_position, written_at) \
                 VALUES ({actor}, '{id}', 0, 1, '2026-12-13T00:00:00Z')"
            )
        };
        let run =
            async |sql: String| db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).statement().await?)).await;

        assert_eq!(
            columns("lamport_append_receipts").await,
            [
                "id",
                "actor",
                "append_id",
                "first_position",
                "next_position",
                "written_at"
            ]
        );
        for actor in ["'7'", "'8'", "NULL"] {
            run(insert(actor, "cmd-1")).await.unwrap();
            let repeated = run(insert(actor, "cmd-1")).await.unwrap_err().to_string();

            assert!(
                repeated.contains("violates unique constraint"),
                "an append id {actor} repeats is a unique violation: {repeated}"
            );
        }
    }

    #[laravel::test(app = crate::support::create)]
    async fn every_table_has_a_primary_key_so_its_rows_can_be_replicated(_app: Application) {
        let without = db::query!(
            "SELECT c.relname::text FROM pg_class c \
             WHERE c.relkind = 'r' AND c.relnamespace = current_schema()::regnamespace \
             AND c.relname LIKE 'lamport\\_%' \
             AND NOT EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary)"
        )
        .select_as::<String>()
        .await
        .unwrap();

        assert_eq!(without, [] as [String; 0]);
    }

    #[laravel::test(app = crate::support::create)]
    async fn a_checkpoint_holds_each_processors_position_once(_app: Application) {
        let insert = |processor: &str, position: i64| {
            format!("INSERT INTO lamport_checkpoints (processor, position) VALUES ('{processor}', {position})")
        };
        let run =
            async |sql: String| db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).statement().await?)).await;

        assert_eq!(columns("lamport_checkpoints").await, ["processor", "position"]);
        run(insert("roster", 0)).await.unwrap();
        let repeated = run(insert("roster", 3)).await.unwrap_err().to_string();
        let negative = run(insert("waitlist", -1)).await.unwrap_err().to_string();

        assert!(
            repeated.contains("violates unique constraint") || repeated.contains("duplicate key"),
            "a processor has one checkpoint: {repeated}"
        );
        assert!(
            negative.contains("violates check constraint"),
            "a position is never negative: {negative}"
        );
    }

    #[laravel::test(app = crate::support::create)]
    async fn a_snapshot_has_one_row_per_32_byte_key_and_a_head_never_negative(_app: Application) {
        let insert = |key: &str, head: i64| {
            format!(
                "INSERT INTO lamport_snapshots (key, command, version, criteria, head, state, written_at) \
                 VALUES (decode('{key}', 'hex'), 'Subscribe', 1, '[]', {head}, '{{}}', '2026-12-21T00:00:00Z')"
            )
        };
        let run =
            async |sql: String| db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).statement().await?)).await;
        let key = "ab".repeat(32);

        assert_eq!(
            columns("lamport_snapshots").await,
            ["key", "command", "version", "criteria", "head", "state", "written_at"]
        );
        run(insert(&key, 3)).await.unwrap();
        let repeated = run(insert(&key, 4)).await.unwrap_err().to_string();
        assert!(
            repeated.contains("violates unique constraint"),
            "one row per key: {repeated}"
        );
        for (row, why) in [
            (insert(&"ab".repeat(31), 3), "a key of 31 bytes"),
            (insert(&"cd".repeat(32), -1), "a negative head"),
        ] {
            let refused = run(row).await.unwrap_err().to_string();
            assert!(refused.contains("violates check constraint"), "{why}: {refused}");
        }
    }

    #[laravel::test(app = crate::support::create)]
    async fn a_parked_event_has_failed_or_waits_behind_one_that_did(_app: Application) {
        let insert = |processor: &str, position: i64, values: &str, failure: &str| {
            format!(
                "INSERT INTO lamport_parked (processor, position, tag_key, tag_values, attempts, error, retry_at) \
                 VALUES ('{processor}', {position}, 'course', '{values}', {failure})"
            )
        };
        let run =
            async |sql: String| db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).statement().await?)).await;
        let (failed, waits) = ("1, 'no seat', '2026-12-21T00:00:00Z'", "0, NULL, NULL");

        assert_eq!(
            columns("lamport_parked").await,
            [
                "processor",
                "position",
                "tag_key",
                "tag_values",
                "attempts",
                "error",
                "retry_at"
            ]
        );
        run(insert("roster", 3, "{rust-101}", failed)).await.unwrap();
        run(insert("roster", 5, "{rust-101,go-101}", waits)).await.unwrap();
        run(insert("waitlist", 3, "{rust-101}", waits)).await.unwrap();
        let repeated = run(insert("roster", 3, "{rust-101}", waits)).await.unwrap_err();
        assert!(
            repeated.to_string().contains("violates unique constraint"),
            "a processor parks an event once: {repeated}"
        );
        for (row, why) in [
            (insert("roster", -1, "{rust-101}", waits), "a negative position"),
            (insert("roster", 7, "{}", waits), "no value to wait for"),
            (
                insert("roster", 7, "{rust-101}", "1, NULL, NULL"),
                "a failure without its error",
            ),
            (
                insert("roster", 7, "{rust-101}", "1, 'no seat', NULL"),
                "a failure never tried again",
            ),
            (
                insert("roster", 7, "{rust-101}", "0, 'no seat', '2026-12-21T00:00:00Z'"),
                "an error without an attempt",
            ),
        ] {
            let refused = run(row).await.unwrap_err().to_string();
            assert!(refused.contains("violates check constraint"), "{why}: {refused}");
        }
    }

    #[laravel::test(app = crate::support::create)]
    async fn the_inbox_takes_each_actors_idempotency_key_once_and_known_statuses_only(_app: Application) {
        let insert = |actor: &str, key: &str, status: &str| {
            format!(
                "INSERT INTO lamport_commands (actor, idempotency_key, name, payload, log_context, status, available_at, \
                 created_at, updated_at) VALUES ({actor}, '{key}', 'Subscribe', '{{}}', '{{}}', '{status}', '2026-12-13T00:00:00Z', '2026-12-13T00:00:00Z', '2026-12-13T00:00:00Z')"
            )
        };
        let run =
            async |sql: String| db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).statement().await?)).await;

        for actor in ["'7'", "'8'", "NULL"] {
            run(insert(actor, "req-1", "pending")).await.unwrap();
            let repeated = run(insert(actor, "req-1", "pending")).await.unwrap_err().to_string();

            assert!(
                repeated.contains("violates unique constraint"),
                "a key {actor} repeats is a unique violation: {repeated}"
            );
        }
        let unknown = run(insert("NULL", "req-2", "running")).await.unwrap_err().to_string();

        assert!(
            unknown.contains("violates check constraint"),
            "an unknown status is a check violation: {unknown}"
        );
    }

    #[laravel::test(app = crate::support::create)]
    async fn dropping_a_contexts_tables_removes_every_one_that_exists(_app: Application) {
        let courses = ContextTables::new(&ContextName::new("courses").unwrap()).unwrap();
        db::transaction(async |tx| lamport::create_context_tables(tx, &courses).await)
            .await
            .unwrap();
        assert_eq!(tables_like("courses\\_%").await.len(), 12);

        db::transaction(async |tx| lamport::drop_context_tables(tx, &courses).await)
            .await
            .unwrap();
        db::transaction(async |tx| lamport::drop_context_tables(tx, &courses).await)
            .await
            .unwrap();

        assert_eq!(tables_like("courses\\_%").await, Vec::<String>::new());
    }

    #[laravel::test(app = crate::support::create)]
    async fn personal_data_on_its_own_connection_gets_its_tables_there_and_not_with_the_events(_app: Application) {
        let courses = ContextTables {
            personal_connection: Some("vault".to_owned()),
            ..ContextTables::new(&ContextName::new("courses").unwrap()).unwrap()
        };

        db::transaction(async |tx| lamport::create_context_tables(tx, &courses).await)
            .await
            .unwrap();
        let with_the_events = tables_like("courses\\_%").await;
        db::transaction(async |tx| lamport::create_personal_tables(tx, &courses).await)
            .await
            .unwrap();
        db::transaction(async |tx| lamport::drop_context_tables(tx, &courses).await)
            .await
            .unwrap();
        let left = tables_like("courses\\_%").await;

        assert_eq!(with_the_events.len(), 10);
        assert!(!with_the_events.contains(&"courses_personal".to_owned()));
        assert_eq!(left, ["courses_erasures", "courses_personal"]);
    }

    /// Returns a store that knows `context` under its default tables.
    fn store_of(context: &ContextName) -> Store {
        Store::postgres([(context.clone(), ContextTables::new(context).unwrap())]).unwrap()
    }

    /// One event to append.
    fn one_event() -> Append {
        Append {
            events: vec![crate::support::event("Seated", &[])],
            ..Append::default()
        }
    }

    /// Removes a column of the default context's events, in the test's transaction.
    async fn drop_the_trace_column() {
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe("ALTER TABLE lamport_events DROP COLUMN trace"))
            .statement()
            .await
            .unwrap();
    }

    /// Checks that `error` is PostgreSQL's `code`, and says which context's tables are not this
    /// version's and what creates or upgrades them.
    #[track_caller]
    fn assert_names_the_migration(error: &Error, context: &str, code: &str) {
        let Error::Storage(message) = error else {
            panic!("expected the database's failure, not {error:?}");
        };
        assert!(message.starts_with(&format!("SQLSTATE {code} ")), "{message}");
        for part in [
            format!("the tables of the context `{context}` are missing or older than this version of Lamport"),
            "`lamport::migration!`".to_owned(),
            "`UPGRADE.md`".to_owned(),
        ] {
            assert!(message.contains(&part), "`{part}` is not in: {message}");
        }
    }

    #[laravel::test(app = crate::support::create)]
    async fn an_append_to_a_context_without_tables_names_the_context_and_its_migration(_app: Application) {
        let ghost = ContextName::new("ghost").unwrap();

        let error = store_of(&ghost).append(&ghost, &one_event()).await.unwrap_err();

        assert_names_the_migration(&error, "ghost", "42P01");
    }

    #[laravel::test(app = crate::support::create)]
    async fn a_read_of_a_context_without_tables_names_the_context_and_its_migration(_app: Application) {
        let ghost = ContextName::new("ghost").unwrap();

        let error = store_of(&ghost).read(&ghost, &[], Position::ZERO, None).await;

        assert_names_the_migration(&error.unwrap_err(), "ghost", "42P01");
    }

    #[laravel::test(app = crate::support::create)]
    async fn an_append_to_tables_that_lack_a_column_names_the_context_and_the_upgrade_guide(_app: Application) {
        let context = ContextName::default();
        drop_the_trace_column().await;

        let error = store_of(&context).append(&context, &one_event()).await.unwrap_err();

        assert_names_the_migration(&error, "lamport", "42703");
    }

    #[laravel::test(app = crate::support::create)]
    async fn a_read_of_tables_that_lack_a_column_names_the_context_and_the_upgrade_guide(_app: Application) {
        let context = ContextName::default();
        drop_the_trace_column().await;

        let error = store_of(&context).read(&context, &[], Position::ZERO, None).await;

        assert_names_the_migration(&error.unwrap_err(), "lamport", "42703");
    }

    #[laravel::test(app = crate::support::create)]
    async fn any_other_failure_of_the_database_reads_as_it_did(_app: Application) {
        let context = ContextName::default();
        db::default_connection()
            .unwrap()
            .query(AssertSqlSafe("ALTER TABLE lamport_events ADD CHECK (name <> 'Seated')"))
            .statement()
            .await
            .unwrap();

        let error = store_of(&context).append(&context, &one_event()).await.unwrap_err();

        let Error::Storage(message) = error else {
            panic!("expected the database's failure, not {error:?}");
        };
        assert!(
            message.starts_with("SQLSTATE 23514 (") && !message.contains("migration"),
            "{message}"
        );
    }

    #[laravel::test(app = crate::support::create)]
    async fn tables_with_the_same_name_are_refused_before_anything_is_created(_app: Application) {
        let courses = ContextName::new("courses").unwrap();
        let tables = ContextTables {
            tags: lamport::TableName::new("courses_events").unwrap(),
            ..ContextTables::new(&courses).unwrap()
        };

        let error = db::transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
            .await
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "invalid input: a context's tables need names of their own; `courses_events` is used twice"
        );
        assert_eq!(tables_like("courses\\_%").await, Vec::<String>::new());
    }
}
