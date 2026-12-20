//! Append receipts: kept for a window, then pruned.

use std::time::Duration;

use lamport::{Append, AppendId, ContextName, Store};

use crate::support::event;

/// An append of one event under `id`.
fn once(id: &str) -> Append {
    Append {
        events: vec![event("A", &[])],
        id: Some(AppendId::new(id).unwrap()),
        ..Append::default()
    }
}

const DAY: Duration = Duration::from_hours(24);

#[tokio::test]
async fn the_memory_engine_keeps_its_receipts() {
    let store = Store::memory();
    let context = ContextName::default();
    let first = store.append(&context, &once("a")).await.unwrap();

    assert_eq!(store.prune_receipts(Duration::ZERO).await, Ok(0));
    assert_eq!(store.append(&context, &once("a")).await, Ok(first));
}

mod slow {
    use lamport::{ContextName, Position};
    use laravel::testing::prelude::*;

    use super::{DAY, once};

    #[laravel::test(app = crate::support::create)]
    async fn receipts_older_than_the_window_are_pruned_and_younger_ones_still_deduplicate(app: Application) {
        let store = crate::support::postgres();
        let (context, billing) = (ContextName::default(), ContextName::new("billing").unwrap());
        store.append(&context, &once("old")).await.unwrap();
        store.append(&billing, &once("old")).await.unwrap();
        app.travel(2.days());
        let recent = store.append(&context, &once("recent")).await.unwrap();

        assert_eq!(store.prune_receipts(DAY).await, Ok(2));

        assert_eq!(store.append(&context, &once("recent")).await, Ok(recent));
        let again = store.append(&context, &once("old")).await.unwrap();
        assert_eq!(
            again.first,
            Position::new(2),
            "an append whose receipt is gone is made again"
        );
        assert_eq!(store.prune_receipts(DAY).await, Ok(0));
    }
}
