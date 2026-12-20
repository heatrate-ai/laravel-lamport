//! `project::<P>()` and `replay::<P>()`: an event processor run in a test until it is caught up.

use lamport_processors::{Processed, Processor, Processors, Progress, Replayed};

use crate::execute::{Running, running};

/// Runs the registered processor `P` until it has applied every event its criteria select.
///
/// It applies the events after the processor's checkpoint, in its context or the default one,
/// however many there are, on the application's store, the memory store [`fake`](super::fake)
/// swaps in included. Call it after the requests or commands that append, then check the read
/// model.
///
/// # Examples
///
/// ```ignore
/// app.post("/courses/c1/subscriptions").json(json!({ "student": "s1" })).await.assert_created();
///
/// lamport::testing::project::<CourseRoster>().await;
///
/// assert_eq!(roster("c1").await, ["s1"]);
/// ```
///
/// # Panics
///
/// Panics outside an application's context, if `P` is not registered, if the store fails, if a
/// batch fails, if another worker holds the processor's checkpoint, or if the processor has
/// parked an event it failed to apply, naming each such event's position and error.
pub async fn project<P: Processor>() -> Processed {
    let Running { context, store, .. } = running(None)
        .await
        .unwrap_or_else(|error| panic!("cannot run the processor `{}`: {error}", P::NAME));
    let processors = registry::<P>().await;
    let processed = lamport_processors::catch_up(&store, &processors, &context, P::NAME)
        .await
        .unwrap_or_else(|error| panic!("the processor `{}` failed: {error}", P::NAME));
    let processed = caught_up::<P>(processed);
    nothing_parked::<P>().await;
    processed
}

/// Empties the read model of the registered processor `P`, and builds it again from the first
/// event.
///
/// As [`lamport::replay`](crate::replay) does, with `P`'s name. On the memory store, what a
/// failed `reset` wrote stays.
///
/// # Examples
///
/// ```ignore
/// lamport::testing::replay::<CourseRoster>().await;
///
/// assert_eq!(roster("c1").await, ["s1"]);
/// ```
///
/// # Panics
///
/// Panics outside an application's context, if `P` is not registered, if the store fails, if
/// the reset or a batch fails, if another worker holds the processor's checkpoint, or if the
/// processor has parked an event it failed to apply, naming each such event's position and error.
pub async fn replay<P: Processor>() -> Processed {
    registry::<P>().await;
    match crate::replay(P::NAME)
        .await
        .unwrap_or_else(|error| panic!("the processor `{}` failed: {error}", P::NAME))
    {
        Replayed::NotRewound { error, .. } => panic!("the processor `{}` failed to reset: {error}", P::NAME),
        Replayed::Rewound(processed) => {
            let processed = caught_up::<P>(processed);
            nothing_parked::<P>().await;
            processed
        }
    }
}

/// Checks that the processor `P` has parked nothing.
///
/// # Panics
///
/// Panics if the store fails, or if `P` has parked an event it failed to apply, naming each one's
/// position, name, how many events wait for it, and error.
async fn nothing_parked<P: Processor>() {
    let parked = crate::parked(Some(P::NAME))
        .await
        .unwrap_or_else(|error| panic!("cannot read what the processor `{}` parked: {error}", P::NAME));
    let failures: Vec<String> = parked
        .iter()
        .flat_map(|parked| &parked.failures)
        .map(|failure| {
            format!(
                "the event at position {} (`{}`, {} waiting for it): {}",
                failure.position, failure.name, failure.waiting, failure.error
            )
        })
        .collect();
    assert!(
        failures.is_empty(),
        "the processor `{}` parked events it failed to apply: {}",
        P::NAME,
        failures.join("; ")
    );
}

/// Returns the application's processors, after checking `P` is among them.
///
/// # Panics
///
/// Panics outside an application's context, or if `P` is not registered.
async fn registry<P: Processor>() -> laravel::container::Inject<Processors> {
    let processors = laravel::container::resolve::<Processors>()
        .await
        .unwrap_or_else(|error| panic!("the processor registry: {error}"));
    assert!(
        processors.names().any(|name| name == P::NAME),
        "the processor `{}` is not registered; add it with `app.lamport_processors().add(..)`",
        P::NAME
    );
    processors
}

/// Returns `processed` if the processor caught up.
///
/// # Panics
///
/// Panics if the processor failed, or another worker held its checkpoint.
fn caught_up<P: Processor>(processed: Processed) -> Processed {
    match &processed.progress {
        Progress::Advanced { .. } => processed,
        Progress::Failed { error } => panic!("the processor `{}` failed: {error}", P::NAME),
        Progress::Busy => panic!("another worker is running the processor `{}`", P::NAME),
    }
}
