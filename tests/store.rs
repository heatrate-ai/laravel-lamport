use lamport::{Append, ContextName, Position, Store};

use crate::support::{event, tagged};

#[tokio::test]
async fn a_store_reads_back_what_was_appended() {
    let store = Store::memory();
    let context = ContextName::default();
    let append = Append {
        events: vec![
            event("CourseDefined", &[("course", "c1")]),
            event("CourseDefined", &[("course", "c2")]),
        ],
        condition: None,
        id: None,
    };

    store.append(&context, &append).await.unwrap();
    let selection = store
        .read(&context, &[tagged(&[("course", "c2")])], Position::ZERO, None)
        .await
        .unwrap();

    assert_eq!(selection.head, Position::new(2));
    assert_eq!(selection.events.len(), 1);
    assert_eq!(selection.events[0].position, Position::new(1));
    assert_eq!(
        selection.events[0].tags,
        event("CourseDefined", &[("course", "c2")]).tags
    );
}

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
