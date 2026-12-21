//! Personal data kept on a connection apart from the events: written first, read in one query,
//! and pruned once no event refers to it. The reads of `personal_data` run here too.

pub mod slow {
    use fail::FailScenario;
    use lamport::{
        Append, ContextName, ContextTables, Error, Event, Metadata, NewEvent, PersonalDataErased, Position, Store,
        TableName, Tag,
    };
    use laravel::db::{self, AssertSqlSafe};
    use laravel::testing::prelude::*;

    use crate::personal_data::{ada_and_bob, registered};
    use crate::support::committed::{COMMITTED, committed_database};

    /// The default context's tables, with the personal data on the database that commits, under
    /// names of this test process, so test processes running at once never meet.
    fn apart() -> ContextTables {
        let process = std::process::id();
        ContextTables {
            personal_connection: Some(COMMITTED.to_owned()),
            personal: TableName::new(format!("apart_{process}_personal")).unwrap(),
            erasures: TableName::new(format!("apart_{process}_erasures")).unwrap(),
            ..ContextTables::new(&ContextName::default()).unwrap()
        }
    }

    /// Creates the personal tables, afresh, on the database that commits, and returns a store
    /// keeping the default context's personal data there.
    pub async fn store(app: &Application) -> Store {
        committed_database(app).await;
        drop_personal_tables().await;
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::create_personal_tables(tx, &apart()).await)
            .await
            .unwrap();
        let billing = ContextName::new("billing").unwrap();
        Store::postgres([
            (ContextName::default(), apart()),
            (billing.clone(), ContextTables::new(&billing).unwrap()),
        ])
        .unwrap()
    }

    /// Drops the personal tables of this test process.
    pub async fn drop_personal_tables() {
        db::connection(COMMITTED)
            .unwrap()
            .transaction(async |tx| lamport::drop_personal_tables(tx, &apart()).await)
            .await
            .unwrap();
    }

    /// The personal rows on the database that commits: subject and fields.
    async fn kept_apart() -> Vec<(String, Option<String>)> {
        db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!(
                r#"SELECT subject_value, fields::text FROM "{}" ORDER BY subject_value"#,
                apart().personal
            )))
            .select_as::<(String, Option<String>)>()
            .await
            .unwrap()
    }

    /// The personal rows on the events' own database.
    async fn kept_beside() -> i64 {
        db::query!("SELECT count(*) FROM lamport_personal")
            .scalar::<i64>()
            .await
            .unwrap()
            .unwrap()
    }

    #[laravel::test(app = crate::support::create)]
    async fn personal_data_on_another_connection_is_kept_only_there(app: Application) {
        let store = store(&app).await;

        ada_and_bob(&store, &ContextName::default()).await;

        assert_eq!(
            kept_apart().await,
            [
                ("ada".to_owned(), Some(r#"{"email":"ada@example.com"}"#.to_owned())),
                ("bob".to_owned(), Some(r#"{"email":"bob@example.com"}"#.to_owned())),
            ]
        );
        assert_eq!(kept_beside().await, 0);
        drop_personal_tables().await;
    }

    #[laravel::test(app = crate::support::create)]
    async fn personal_data_whose_append_failed_is_pruned_an_hour_after_it_was_written(app: Application) {
        let scenario = FailScenario::setup();
        let store = store(&app).await;
        let context = ContextName::default();
        let ada = Append {
            events: vec![NewEvent::from_event(&registered("ada", "ada@example.com")).unwrap()],
            ..Append::default()
        };
        fail::cfg(lamport::failpoints::AFTER_PERSONAL_WRITE, "1*return").unwrap();
        let failed = store.append(&context, &ada).await;
        app.travel(30.minutes());
        let bob = Append {
            events: vec![NewEvent::from_event(&registered("bob", "bob@example.com")).unwrap()],
            ..Append::default()
        };
        assert_eq!(store.append(&context, &bob).await.map(|_| ()), Ok(()));

        let early = store.prune_personal(std::time::Duration::from_hours(1)).await;
        app.travel(45.minutes());
        let pruned = store.prune_personal(std::time::Duration::from_hours(1)).await;

        assert_eq!(
            failed.map(|_| ()),
            Err(Error::Storage(
                "a failure was injected after the personal data was written".to_owned()
            ))
        );
        assert_eq!(early, Ok(0), "written within the hour");
        assert_eq!(pruned, Ok(1));
        assert_eq!(
            kept_apart().await,
            [("bob".to_owned(), Some(r#"{"email":"bob@example.com"}"#.to_owned()))],
            "an event refers to Bob's data"
        );
        drop_personal_tables().await;
        scenario.teardown();
    }

    #[laravel::test(app = crate::support::create)]
    async fn an_erase_stopped_before_its_event_is_finished_by_the_next(app: Application) {
        let store = store(&app).await;
        let context = ContextName::default();
        ada_and_bob(&store, &context).await;
        let ada = Tag::new("student", "ada").unwrap();
        store.erase(&ada, &Metadata::default()).await.unwrap();
        // As if the erase stopped after the personal data's transaction committed.
        db::connection(COMMITTED)
            .unwrap()
            .query(AssertSqlSafe(format!(
                r#"UPDATE "{}" SET announced_at = NULL"#,
                apart().erasures
            )))
            .statement()
            .await
            .unwrap();
        let head = store.read(&context, &[], Position::new(0), None).await.unwrap().head;

        let finished = store.erase(&ada, &Metadata::default()).await;
        let again = store.erase(&ada, &Metadata::default()).await;

        let read = store.read(&context, &[], Position::new(0), None).await.unwrap();
        assert_eq!((finished, again), (Ok(0), Ok(0)));
        assert_eq!(
            read.head,
            Position::new(head.value() + 1),
            "the event is appended once more"
        );
        assert_eq!(
            read.events.last().map(|event| event.name.as_str()),
            Some(<PersonalDataErased as Event>::NAME)
        );
        drop_personal_tables().await;
    }
}
