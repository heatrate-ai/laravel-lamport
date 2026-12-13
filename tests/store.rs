use lamport::{Append, ContextName, ContextTables, Error, Position, Store, TableName};

use crate::support::event;

#[tokio::test]
async fn clones_of_a_store_share_its_events() {
    let store = Store::memory();
    let clone = store.clone();
    let context = ContextName::default();
    let append = Append {
        events: vec![event("CourseDefined", &[("course", "c1")])],
        condition: None,
        id: None,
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
        condition: None,
        id: None,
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
