use lamport::{Append, ContextName, ContextTables, Error, Position, Store, TableName};

use crate::support::event;

#[tokio::test]
async fn clones_of_a_store_share_its_events() {
    let store = Store::memory();
    let clone = store.clone();
    let context = ContextName::default();
    let append = Append {
        events: vec![event("CourseDefined", &[("course", "c1")])],
        ..Append::default()
    };

    clone.append(&context, &append).await.unwrap();

    assert_eq!(
        store
            .read(&context, &[], Position::ZERO, None)
            .await
            .unwrap()
            .events
            .len(),
        1
    );
}

#[tokio::test]
async fn a_postgres_store_refuses_a_context_it_was_not_given() {
    let store = crate::support::postgres();
    let courses = ContextName::new("courses").unwrap();

    let expected = Err(Error::Invalid("the context `courses` is not configured".to_owned()));
    assert_eq!(store.read(&courses, &[], Position::ZERO, None).await, expected);
    let append = Append {
        events: vec![event("A", &[])],
        ..Append::default()
    };
    assert_eq!(
        store.append(&courses, &append).await.map(|_| ()),
        expected.map(|_: lamport::Selection| ())
    );
}

#[test]
fn a_postgres_store_refuses_a_table_two_contexts_share_or_a_context_given_twice() {
    let billing = ContextName::new("billing").unwrap();
    let courses = ContextName::new("courses").unwrap();
    let sharing = ContextTables {
        tags: TableName::new("billing_tags").unwrap(),
        ..ContextTables::new(&courses).unwrap()
    };

    assert_eq!(
        Store::postgres([
            (billing.clone(), ContextTables::new(&billing).unwrap()),
            (courses, sharing.clone()),
        ])
        .map(|_| ()),
        Err(Error::Invalid(
            "the table `billing_tags` is used by two contexts, or twice by one".to_owned()
        ))
    );
    // On another connection, the same name is another table.
    let elsewhere = ContextTables {
        connection: Some("reporting".to_owned()),
        ..sharing
    };
    Store::postgres([
        (billing.clone(), ContextTables::new(&billing).unwrap()),
        (ContextName::new("courses").unwrap(), elsewhere),
    ])
    .unwrap();
    assert_eq!(
        Store::postgres([
            (billing.clone(), ContextTables::new(&billing).unwrap()),
            (billing.clone(), ContextTables::new(&billing).unwrap()),
        ])
        .map(|_| ()),
        Err(Error::Invalid("the context `billing` is given twice".to_owned()))
    );
}

#[test]
fn a_postgres_store_claims_the_tables_of_personal_data_on_their_own_connection() {
    let billing = ContextName::new("billing").unwrap();
    let courses = ContextName::new("courses").unwrap();
    let apart = |context: &ContextName| ContextTables {
        personal_connection: Some("vault".to_owned()),
        ..ContextTables::new(context).unwrap()
    };
    let sharing = ContextTables {
        personal: TableName::new("people").unwrap(),
        ..apart(&courses)
    };

    assert_eq!(
        Store::postgres([
            (
                billing.clone(),
                ContextTables {
                    personal: TableName::new("people").unwrap(),
                    ..apart(&billing)
                }
            ),
            (courses.clone(), sharing.clone()),
        ])
        .map(|_| ()),
        Err(Error::Invalid(
            "the table `people` is used by two contexts, or twice by one".to_owned()
        ))
    );
    // Beside the events, the same name is another table.
    Store::postgres([
        (
            billing.clone(),
            ContextTables {
                personal: TableName::new("people").unwrap(),
                ..ContextTables::new(&billing).unwrap()
            },
        ),
        (courses, sharing),
    ])
    .unwrap();
}

#[laravel::test(app = crate::support::committing)]
#[expect(clippy::unused_async, reason = "`laravel::test` runs async tests in the application")]
async fn in_an_application_a_table_on_the_default_connection_named_outright_is_refused(_app: laravel::Application) {
    let default = laravel::db::default_connection().unwrap().name().to_owned();
    let billing = ContextName::new("billing").unwrap();
    let courses = ContextName::new("courses").unwrap();
    let named_outright = ContextTables {
        connection: Some(default),
        tags: TableName::new("billing_tags").unwrap(),
        ..ContextTables::new(&courses).unwrap()
    };

    assert_eq!(
        Store::postgres([
            (billing.clone(), ContextTables::new(&billing).unwrap()),
            (courses, named_outright),
        ])
        .map(|_| ()),
        Err(Error::Invalid(
            "the table `billing_tags` is used by two contexts, or twice by one".to_owned()
        ))
    );
}

mod slow {
    use lamport::{Append, ContextName, Error, NewEvent, Payload};
    use laravel::db;
    use laravel::testing::prelude::*;

    use crate::support::event;

    #[laravel::test(app = crate::support::create)]
    async fn a_database_error_names_its_code_and_query_but_never_a_payload(_app: Application) {
        // A database message can quote a bound value; this trigger's does.
        db::query!(
            "CREATE FUNCTION refuse_payload() RETURNS trigger AS $$ \
             BEGIN RAISE EXCEPTION 'refused %', NEW.payload; END $$ LANGUAGE plpgsql"
        )
        .statement()
        .await
        .unwrap();
        db::query!(
            "CREATE TRIGGER refuse_payload BEFORE INSERT ON lamport_events \
             FOR EACH ROW EXECUTE FUNCTION refuse_payload()"
        )
        .statement()
        .await
        .unwrap();
        let append = Append {
            events: vec![NewEvent {
                payload: Payload::from_json(r#"{"card":"4111-secret"}"#).unwrap(),
                ..event("A", &[])
            }],
            ..Append::default()
        };

        let Err(Error::Storage(message)) = crate::support::postgres()
            .append(&ContextName::default(), &append)
            .await
        else {
            panic!("the append should fail in the database");
        };
        assert!(!message.contains("secret"), "{message}");
        assert!(message.starts_with("SQLSTATE P0001"), "{message}");
        assert!(
            message.contains("Connection: ") && message.contains("INSERT INTO \"lamport_events\""),
            "{message}"
        );
    }
}
