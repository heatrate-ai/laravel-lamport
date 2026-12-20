//! `StoredEvent::recorded_at`: when an event was appended, by the application's clock.

use std::time::SystemTime;

use lamport::{Append, AppendId, ContextName, Criterion, Position, Store};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

use crate::support::{event, tagged};

/// Checks that events are read back with the time they were appended at, by the application's
/// clock, and that an append repeated later under its id keeps the first time.
async fn events_are_read_with_the_time_they_were_appended(app: &Application, store: Store) {
    let context = ContextName::default();
    let at = |time: &str| time.parse::<Timestamp>().unwrap();
    let (first, later) = (at("2026-12-20T09:00:00.123456Z"), at("2026-12-20T09:05:00Z"));
    let once = Append {
        id: Some(AppendId::new("cmd-1").unwrap()),
        events: vec![event("A", &[("k", "1")]), event("B", &[])],
        ..Append::default()
    };
    app.travel_to(first);
    store.append(&context, &once).await.unwrap();
    app.travel_to(later);
    store.append(&context, &once).await.unwrap();
    let another = Append {
        events: vec![event("C", &[("k", "1")])],
        ..Append::default()
    };
    store.append(&context, &another).await.unwrap();

    let times = async |criteria: &[Criterion]| {
        let read = store.read(&context, criteria, Position::ZERO, None).await.unwrap();
        read.events.iter().map(|event| event.recorded_at).collect::<Vec<_>>()
    };
    let (first, later) = (
        SystemTime::try_from(first).unwrap(),
        SystemTime::try_from(later).unwrap(),
    );
    assert_eq!(times(&[]).await, [first, first, later]);
    assert_eq!(times(&[tagged(&[("k", "1")])]).await, [first, later]);
}

/// Returns an application whose memory store the provider built, on the application's clock.
fn in_memory() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("LAMPORT_STORE", "memory")
        .with_providers(|providers| {
            providers.add(lamport::LamportServiceProvider);
        })
        .create()
}

#[laravel::test(app = in_memory)]
async fn memory_events_are_read_with_the_time_they_were_appended(app: Application) {
    let store = (*app.resolve::<Store>().await).clone();
    events_are_read_with_the_time_they_were_appended(&app, store).await;
}

mod slow {
    #[laravel::test(app = crate::support::create)]
    async fn postgres_events_are_read_with_the_time_they_were_appended(app: laravel::Application) {
        super::events_are_read_with_the_time_they_were_appended(&app, crate::support::postgres()).await;
    }
}
