//! A context's tables: their names, and the migration that creates them.

use lamport::{ContextName, ContextTables, Error, TableName};

fn context(name: &str) -> ContextName {
    ContextName::new(name).unwrap()
}

fn names(tables: &ContextTables) -> [&str; 4] {
    [
        tables.events.as_str(),
        tables.tags.as_str(),
        tables.append_receipts.as_str(),
        tables.head.as_str(),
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
            "billing_append_receipts",
            "billing_head"
        ]
    );
    assert_eq!(billing.connection, None);
    assert_eq!(
        names(&ContextTables::new(&ContextName::default()).unwrap()),
        [
            "lamport_events",
            "lamport_tags",
            "lamport_append_receipts",
            "lamport_head"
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

mod slow {
    use lamport::{ContextName, ContextTables};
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
                "lamport_events",
                "lamport_head",
                "lamport_tags"
            ]
        );
        assert_eq!(
            tables_like("billing\\_%").await,
            [
                "billing_append_receipts",
                "billing_events",
                "billing_head",
                "billing_tags"
            ]
        );
        assert_eq!(head("lamport_head").await, [0]);
        assert_eq!(head("billing_head").await, [0]);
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
