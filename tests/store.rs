use lamport::{Append, ContextName, Position, Store};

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
