//! Snapshots kept beside a context's events: read with the events after them, and written.

use lamport::{
    Append, CommandName, ContextName, Criterion, FromSnapshot, NewSnapshot, Position, SnapshotKey, Snapshots, Store,
    StoredSnapshot,
};

use crate::support::{event, tagged};

/// The criteria of the course `id`.
fn course(id: &str) -> Vec<Criterion> {
    vec![tagged(&[("course", id)])]
}

/// The key of the snapshot of `Subscribe` on `criteria`, at `version`, in `context`.
fn key(context: &ContextName, version: u32, criteria: &[Criterion]) -> SnapshotKey {
    Snapshots::<u32>::version(version).key(context, "Subscribe", criteria)
}

/// A snapshot of `Subscribe` on the course `c1`, at version 1, made when the head was `head`.
fn snapshot(context: &ContextName, head: u64, state: &str) -> NewSnapshot {
    NewSnapshot {
        key: key(context, 1, &course("c1")),
        command: CommandName::new("Subscribe").unwrap(),
        version: 1,
        criteria: course("c1"),
        head: Position::new(head),
        state: state.to_owned(),
    }
}

/// Appends one event of the course `id`.
async fn subscribed(store: &Store, context: &ContextName, id: &str) {
    let append = Append {
        events: vec![event("StudentSubscribed", &[("course", id)])],
        ..Append::default()
    };
    store.append(context, &append).await.unwrap();
}

/// Returns the positions of the events a read from a snapshot found.
fn positions(read: &FromSnapshot) -> Vec<u64> {
    read.selection
        .events
        .iter()
        .map(|event| event.position.value())
        .collect()
}

async fn a_read_without_a_snapshot_returns_every_selected_event(store: Store) {
    let context = ContextName::default();
    subscribed(&store, &context, "c1").await;
    subscribed(&store, &context, "c2").await;
    subscribed(&store, &context, "c1").await;

    let read = store
        .read_from_snapshot(&context, &course("c1"), &key(&context, 1, &course("c1")), None)
        .await
        .unwrap();

    assert_eq!(read.snapshot, None);
    assert_eq!(positions(&read), [0, 2]);
    assert_eq!(read.selection.head, Position::new(3));
}

async fn a_read_with_a_limit_returns_the_first_events_from_the_snapshots_head_on(store: Store) {
    let context = ContextName::default();
    for id in ["c1", "c1", "c2", "c1", "c1"] {
        subscribed(&store, &context, id).await;
    }
    let key = key(&context, 1, &course("c1"));
    let criteria = course("c1");
    let first = store.read_from_snapshot(&context, &criteria, &key, Some(2)).await;
    assert_eq!(positions(&first.unwrap()), [0, 1], "without a snapshot");
    store
        .write_snapshot(&context, &snapshot(&context, 1, r#"{"taken":1}"#))
        .await
        .unwrap();

    let read = store.read_from_snapshot(&context, &criteria, &key, Some(2)).await;
    let read = read.unwrap();

    assert_eq!(positions(&read), [1, 3]);
    assert_eq!(read.selection.head, Position::new(5));
    assert_eq!(read.snapshot.map(|snapshot| snapshot.head), Some(Position::new(1)));
}

async fn a_read_returns_the_snapshot_and_only_the_events_from_its_head_on(store: Store) {
    let context = ContextName::default();
    for id in ["c1", "c2", "c1"] {
        subscribed(&store, &context, id).await;
    }
    store
        .write_snapshot(&context, &snapshot(&context, 2, r#"{"taken":1}"#))
        .await
        .unwrap();
    subscribed(&store, &context, "c2").await;
    subscribed(&store, &context, "c1").await;

    let read = store
        .read_from_snapshot(&context, &course("c1"), &key(&context, 1, &course("c1")), None)
        .await
        .unwrap();

    assert_eq!(
        read.snapshot,
        Some(StoredSnapshot {
            head: Position::new(2),
            state: r#"{"taken":1}"#.to_owned(),
        })
    );
    assert_eq!(positions(&read), [2, 4]);
    assert_eq!(read.selection.head, Position::new(5));
}

async fn a_write_replaces_the_snapshot_unless_it_is_older(store: Store) {
    let context = ContextName::default();
    for id in ["c1", "c1", "c1"] {
        subscribed(&store, &context, id).await;
    }
    let read = async || {
        store
            .read_from_snapshot(&context, &course("c1"), &key(&context, 1, &course("c1")), None)
            .await
            .unwrap()
    };

    store
        .write_snapshot(&context, &snapshot(&context, 1, r#"{"taken":1}"#))
        .await
        .unwrap();
    store
        .write_snapshot(&context, &snapshot(&context, 3, r#"{"taken":3}"#))
        .await
        .unwrap();
    let newer = read().await;
    store
        .write_snapshot(&context, &snapshot(&context, 2, r#"{"taken":2}"#))
        .await
        .unwrap();

    assert_eq!(
        newer.snapshot.as_ref().map(|snapshot| snapshot.head),
        Some(Position::new(3))
    );
    assert_eq!(
        read().await.snapshot,
        newer.snapshot,
        "an older snapshot never replaces a newer one"
    );
}

async fn another_key_or_context_reads_no_snapshot(store: Store) {
    let (context, billing) = (ContextName::default(), ContextName::new("billing").unwrap());
    subscribed(&store, &context, "c1").await;
    subscribed(&store, &billing, "c1").await;
    store
        .write_snapshot(&context, &snapshot(&context, 1, "{}"))
        .await
        .unwrap();

    for (other, key) in [
        (&context, key(&context, 2, &course("c1"))),
        (&context, key(&context, 1, &course("c2"))),
        (&billing, key(&context, 1, &course("c1"))),
    ] {
        let read = store
            .read_from_snapshot(other, &course("c1"), &key, None)
            .await
            .unwrap();
        assert_eq!(read.snapshot, None);
        assert_eq!(positions(&read), [0]);
    }
}

async fn a_snapshot_past_the_head_is_not_returned(store: Store) {
    let context = ContextName::default();
    subscribed(&store, &context, "c1").await;
    store
        .write_snapshot(&context, &snapshot(&context, 9, "{}"))
        .await
        .unwrap();

    let read = store
        .read_from_snapshot(&context, &course("c1"), &key(&context, 1, &course("c1")), None)
        .await
        .unwrap();

    assert_eq!(read.snapshot, None);
    assert_eq!(positions(&read), [0]);
}

async fn a_snapshot_of_criteria_that_select_everything_reads_every_later_event(store: Store) {
    let context = ContextName::default();
    subscribed(&store, &context, "c1").await;
    subscribed(&store, &context, "c2").await;
    let everything = NewSnapshot {
        key: key(&context, 1, &[]),
        criteria: Vec::new(),
        ..snapshot(&context, 1, "{}")
    };
    store.write_snapshot(&context, &everything).await.unwrap();
    subscribed(&store, &context, "c3").await;

    let read = store
        .read_from_snapshot(&context, &[], &key(&context, 1, &[]), None)
        .await
        .unwrap();

    assert_eq!(
        read.snapshot.as_ref().map(|snapshot| snapshot.head),
        Some(Position::new(1))
    );
    assert_eq!(positions(&read), [1, 2]);
}

#[test]
fn a_snapshots_debug_output_holds_no_state() {
    let context = ContextName::default();
    let new = snapshot(&context, 1, r#"{"secret":"s3cret"}"#);
    let stored = StoredSnapshot {
        head: Position::new(1),
        state: new.state.clone(),
    };

    assert!(!format!("{new:?}{stored:?}").contains("s3cret"));
}

macro_rules! on_both_engines {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(
                #[tokio::test]
                async fn $name() {
                    super::$name(lamport::Store::memory()).await;
                }
            )*
        }

        mod slow {
            $(
                #[laravel::test(app = crate::support::create)]
                async fn $name(_app: laravel::Application) {
                    super::$name(crate::support::postgres()).await;
                }
            )*
        }
    };
}

on_both_engines!(
    a_read_without_a_snapshot_returns_every_selected_event,
    a_read_with_a_limit_returns_the_first_events_from_the_snapshots_head_on,
    a_read_returns_the_snapshot_and_only_the_events_from_its_head_on,
    a_write_replaces_the_snapshot_unless_it_is_older,
    another_key_or_context_reads_no_snapshot,
    a_snapshot_past_the_head_is_not_returned,
    a_snapshot_of_criteria_that_select_everything_reads_every_later_event,
);

mod kept {
    mod slow {
        use lamport::ContextName;
        use laravel::db;

        use super::super::{course, key, snapshot};

        #[laravel::test(app = crate::support::create)]
        async fn a_snapshot_keeps_its_criteria_so_those_of_a_tag_can_be_found(_app: laravel::Application) {
            let store = crate::support::postgres();
            let context = ContextName::default();
            store
                .write_snapshot(&context, &snapshot(&context, 0, "{}"))
                .await
                .unwrap();
            let other = lamport::NewSnapshot {
                key: key(&context, 1, &course("c2")),
                criteria: course("c2"),
                ..snapshot(&context, 0, "{}")
            };
            store.write_snapshot(&context, &other).await.unwrap();

            let tagged = r#"[{"tags": [["course", "c1"]]}]"#;
            let found =
                db::query!("SELECT encode(key, 'hex') FROM lamport_snapshots WHERE criteria @> {tagged}::text::jsonb")
                    .select_as::<String>()
                    .await
                    .unwrap();

            assert_eq!(found, [key(&context, 1, &course("c1")).to_string()]);
        }
    }
}

/// Checks that pruning deletes, from every context, the snapshots not written within `window`,
/// and keeps those written or written again since.
async fn snapshots_not_written_within_the_window_are_pruned(app: &laravel::Application, store: Store) {
    use laravel::testing::prelude::*;

    let (context, billing) = (ContextName::default(), ContextName::new("billing").unwrap());
    for id in ["c1", "c2", "c3"] {
        subscribed(&store, &context, id).await;
    }
    subscribed(&store, &billing, "c1").await;
    let of = |context: &ContextName, id: &str| NewSnapshot {
        key: key(context, 1, &course(id)),
        criteria: course(id),
        ..snapshot(context, 1, "{}")
    };
    for (context, id) in [(&context, "c1"), (&context, "c3"), (&billing, "c1")] {
        store.write_snapshot(context, &of(context, id)).await.unwrap();
    }
    app.travel(2.days());
    store.write_snapshot(&context, &of(&context, "c2")).await.unwrap();
    store.write_snapshot(&context, &of(&context, "c3")).await.unwrap();

    assert_eq!(store.prune_snapshots(std::time::Duration::from_hours(24)).await, Ok(2));

    let kept = async |context: &ContextName, id: &str| {
        let (criteria, key) = (course(id), key(context, 1, &course(id)));
        let read = store.read_from_snapshot(context, &criteria, &key, None).await.unwrap();
        read.snapshot.is_some()
    };
    assert!(!kept(&context, "c1").await);
    assert!(kept(&context, "c2").await, "written within the window");
    assert!(kept(&context, "c3").await, "written again within the window");
    assert!(!kept(&billing, "c1").await, "every context is pruned");
}

/// Returns an application whose memory store the provider built, on the application's clock.
fn in_memory() -> laravel::Application {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(lamport::LamportServiceProvider);
        })
        .create()
}

#[laravel::test(app = in_memory)]
async fn memory_snapshots_not_written_within_the_window_are_pruned(app: laravel::Application) {
    let store = (*app.resolve::<Store>().await).clone();
    snapshots_not_written_within_the_window_are_pruned(&app, store).await;
}

mod pruned {
    mod slow {
        #[laravel::test(app = crate::support::create)]
        async fn postgres_snapshots_not_written_within_the_window_are_pruned(app: laravel::Application) {
            super::super::snapshots_not_written_within_the_window_are_pruned(&app, crate::support::postgres()).await;
        }
    }
}
