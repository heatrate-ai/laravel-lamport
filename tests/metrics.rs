//! The metrics the store records: each append's time by outcome, how far each processor is
//! behind the head, and how many events it parked.

use lamport::metrics::{APPEND_DURATION_SECONDS, PROCESSOR_LAG_EVENTS, PROCESSOR_PARKED_EVENTS};
use lamport::{Append, Condition, ContextName, Error, Position, ProcessorName, Store, TagKey};

use crate::support::{event, recording, tagged};

fn append(events: usize) -> Append {
    Append {
        events: (0..events)
            .map(|_| event("CourseDefined", &[("course", "c1")]))
            .collect(),
        ..Append::default()
    }
}

/// An append conditional on nothing tagged `course=c1` from the first event.
fn first_course() -> Append {
    Append {
        condition: Some(Condition {
            criteria: vec![tagged(&[("course", "c1")])],
            marker: Position::ZERO,
        }),
        ..append(1)
    }
}

#[tokio::test]
async fn each_append_records_its_time_labeled_with_its_context_and_outcome() {
    let metrics = recording();
    let store = Store::memory();
    let context = ContextName::default();

    store.append(&context, &first_course()).await.unwrap();
    let conflict = store.append(&context, &first_course()).await;

    assert!(matches!(conflict, Err(Error::ConditionFailed)), "{conflict:?}");
    let recorded = metrics.snapshot();
    assert_eq!(
        (
            recorded.get(
                APPEND_DURATION_SECONDS,
                &[("context", "lamport"), ("outcome", "appended")]
            ),
            recorded.get(
                APPEND_DURATION_SECONDS,
                &[("context", "lamport"), ("outcome", "conflict")]
            ),
        ),
        (Some(1.0), Some(1.0))
    );
}

#[tokio::test]
async fn each_batch_records_how_many_events_its_processor_is_behind_the_head() {
    let metrics = recording();
    let store = Store::memory();
    let context = ContextName::default();
    let processor = ProcessorName::new("Roster").unwrap();
    store.append(&context, &append(3)).await.unwrap();
    let labels = [("context", "lamport"), ("processor", "Roster")];

    store
        .process(&context, &processor, &[], 2, None, async |_| Ok::<_, String>(()))
        .await
        .unwrap();
    let behind = metrics.snapshot().get(PROCESSOR_LAG_EVENTS, &labels);
    store
        .process(&context, &processor, &[], 2, None, async |_| Ok::<_, String>(()))
        .await
        .unwrap();
    let caught_up = metrics.snapshot().get(PROCESSOR_LAG_EVENTS, &labels);

    assert_eq!((behind, caught_up), (Some(1.0), Some(0.0)));
}

#[tokio::test]
async fn a_failed_batch_leaves_its_processors_lag_as_it_was() {
    let metrics = recording();
    let store = Store::memory();
    let context = ContextName::default();
    let processor = ProcessorName::new("Roster").unwrap();
    store.append(&context, &append(1)).await.unwrap();

    store
        .process(&context, &processor, &[], 2, None, async |_| Err("refused"))
        .await
        .unwrap();

    let recorded = metrics.snapshot();
    assert_eq!(
        recorded.get(PROCESSOR_LAG_EVENTS, &[("context", "lamport"), ("processor", "Roster")]),
        None
    );
}

#[tokio::test]
async fn a_batch_that_stops_partway_records_how_far_its_processor_is_behind() {
    let metrics = recording();
    let store = Store::memory();
    let context = ContextName::default();
    let processor = ProcessorName::new("Roster").unwrap();
    store.append(&context, &append(3)).await.unwrap();
    let no_event_has_it = TagKey::new("seat").unwrap();

    store
        .process(
            &context,
            &processor,
            &[],
            3,
            Some(&no_event_has_it),
            async |events| match events[0].position.value() {
                1 => Err("refused"),
                _ => Ok(()),
            },
        )
        .await
        .unwrap();

    let recorded = metrics.snapshot();
    assert_eq!(
        recorded.get(PROCESSOR_LAG_EVENTS, &[("context", "lamport"), ("processor", "Roster")]),
        Some(2.0)
    );
}

#[tokio::test]
async fn measuring_a_processor_records_its_lag_and_parked_events() {
    let metrics = recording();
    let store = Store::memory();
    let context = ContextName::default();
    let processor = ProcessorName::new("Roster").unwrap();
    store.append(&context, &append(2)).await.unwrap();
    let labels = [("context", "lamport"), ("processor", "Roster")];

    let nothing = store.measure(&context, &processor).await.unwrap();
    let snapshot = metrics.snapshot();
    let before = (
        snapshot.get(PROCESSOR_LAG_EVENTS, &labels),
        snapshot.get(PROCESSOR_PARKED_EVENTS, &labels),
    );
    store
        .process(
            &context,
            &processor,
            &[],
            2,
            Some(&TagKey::new("course").unwrap()),
            async |events| match events[0].position.value() {
                0 => Err("refused"),
                _ => Ok(()),
            },
        )
        .await
        .unwrap();
    store.append(&context, &append(1)).await.unwrap();
    let measured = store.measure(&context, &processor).await.unwrap();
    let snapshot = metrics.snapshot();

    assert_eq!((nothing.behind(), before), (2, (Some(2.0), Some(0.0))), "never run");
    assert_eq!(
        (
            measured.behind(),
            measured.failed + measured.waiting,
            snapshot.get(PROCESSOR_LAG_EVENTS, &labels),
            snapshot.get(PROCESSOR_PARKED_EVENTS, &labels)
        ),
        (1, 2, Some(1.0), Some(2.0)),
        "one appended since, and the failed event and the one waiting for it"
    );
}

pub mod slow {
    use lamport::metrics::{APPEND_DURATION_SECONDS, PROCESSOR_LAG_EVENTS};
    use lamport::{ContextName, ProcessorName};

    use super::{append, first_course};
    use crate::support::{postgres, recording};

    #[laravel::test(app = crate::support::create)]
    async fn on_postgres_each_append_records_its_time_and_outcome_and_each_batch_its_lag() {
        let metrics = recording();
        let store = postgres();
        let context = ContextName::new("billing").unwrap();
        let processor = ProcessorName::new("Invoices").unwrap();

        store.append(&context, &first_course()).await.unwrap();
        store.append(&context, &first_course()).await.unwrap_err();
        store.append(&context, &append(2)).await.unwrap();
        store
            .process(&context, &processor, &[], 2, None, async |_| Ok::<_, String>(()))
            .await
            .unwrap();

        let recorded = metrics.snapshot();
        assert_eq!(
            (
                recorded.get(
                    APPEND_DURATION_SECONDS,
                    &[("context", "billing"), ("outcome", "appended")]
                ),
                recorded.get(
                    APPEND_DURATION_SECONDS,
                    &[("context", "billing"), ("outcome", "conflict")]
                ),
                recorded.get(
                    PROCESSOR_LAG_EVENTS,
                    &[("context", "billing"), ("processor", "Invoices")]
                ),
            ),
            (Some(2.0), Some(1.0), Some(1.0))
        );
    }
}
