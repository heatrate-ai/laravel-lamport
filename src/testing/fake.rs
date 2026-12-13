//! `fake`: a memory store in place of an application's own, and what was appended to it.

use std::sync::{Mutex, PoisonError};

use lamport_core::{Append, ContextName, Event, Events, Position, StoredEvent};
use lamport_store::Store;
use laravel::Application;

use super::{at_once, described};
use crate::config::Lamport;

/// Swaps a memory [`Store`] into `app` for this test, and returns a handle to check it.
///
/// Every command the application runs afterwards, from a handler or with
/// [`RunsCommands::lamport_command`](super::RunsCommands::lamport_command), reads and appends
/// in memory. Other applications keep their stores. Call it before the requests or commands
/// that use the store. The assertions look at the application's default context.
///
/// # Examples
///
/// ```ignore
/// let lamport = lamport::testing::fake(&app);
/// lamport.given(Events::one(&CourseDefined { course: "c1".into(), capacity: 1 }));
///
/// app.post("/courses/c1/subscriptions").json(json!({ "student": "s1" })).await.assert_created();
///
/// lamport.assert_appended_tagged("student", "s1");
/// ```
///
/// # Panics
///
/// Panics if the configured default context has a name that breaks the rule for names.
#[must_use = "the fake's assertions are made through the handle"]
pub fn fake(app: &Application) -> StoreFake {
    let store = Store::memory();
    app.swap(store.clone());
    let context = app
        .config()
        .get::<Lamport>()
        .map_or_else(ContextName::default, |config| {
            ContextName::new(config.default_context.as_str())
                .unwrap_or_else(|error| panic!("the default context cannot be faked: {error}"))
        });
    StoreFake {
        store,
        context,
        given: Mutex::default(),
    }
}

/// A memory store swapped into an application by [`fake`], with assertions on what the
/// application appended to its default context.
///
/// Events added with [`given`](StoreFake::given) are not counted as appended.
#[derive(Debug)]
pub struct StoreFake {
    store: Store,
    context: ContextName,
    /// The positions of the given events.
    given: Mutex<Vec<Position>>,
}

impl StoreFake {
    /// Appends `events` to the default context, as what exists before the test acts.
    ///
    /// # Panics
    ///
    /// Panics if an event cannot be stored.
    #[track_caller]
    pub fn given(&self, events: Events) -> &Self {
        let events = events
            .into_new_events()
            .unwrap_or_else(|error| panic!("a given event cannot be stored: {error}"));
        let append = Append {
            events,
            condition: None,
            id: None,
        };
        let appended = at_once(self.store.append(&self.context, &append))
            .unwrap_or_else(|error| panic!("the given events cannot be appended: {error}"));
        self.given
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend((appended.first.value()..appended.next.value()).map(Position::new));
        self
    }

    /// Returns the events the application appended to the default context, in order.
    ///
    /// # Panics
    ///
    /// Panics if the memory store fails to read, which it does not.
    #[must_use]
    #[track_caller]
    pub fn appended(&self) -> Vec<StoredEvent> {
        let read = at_once(self.store.read(&self.context, &[], Position::ZERO, None))
            .unwrap_or_else(|error| panic!("the memory store failed to read: {error}"));
        let given = self.given.lock().unwrap_or_else(PoisonError::into_inner);
        read.events
            .into_iter()
            .filter(|event| !given.contains(&event.position))
            .collect()
    }

    /// Checks that the application appended an event of type `E`.
    ///
    /// # Panics
    ///
    /// Panics if no appended event is an `E`.
    #[track_caller]
    pub fn assert_appended<E: Event>(&self) -> &Self {
        let appended = self.appended();
        assert!(
            appended.iter().any(|event| event.name.as_str() == E::NAME),
            "expected an appended `{}`, but the application appended {}",
            E::NAME,
            described(&appended)
        );
        self
    }

    /// Checks that the application appended an event of type `E` for which `predicate` holds.
    ///
    /// # Panics
    ///
    /// Panics if no appended `E` satisfies `predicate`, or one cannot be decoded.
    #[track_caller]
    pub fn assert_appended_where<E: Event>(&self, predicate: impl Fn(&E) -> bool) -> &Self {
        let appended = self.appended();
        let matched = appended.iter().any(|event| match event.decode::<E>() {
            Ok(decoded) => decoded.is_some_and(|decoded| predicate(&decoded)),
            Err(error) => panic!("an appended `{}` cannot be decoded: {error}", E::NAME),
        });
        assert!(
            matched,
            "expected an appended `{}` that matches, but the application appended {}",
            E::NAME,
            described(&appended)
        );
        self
    }

    /// Checks that the application appended an event tagged `key`=`value`.
    ///
    /// # Panics
    ///
    /// Panics if no appended event carries the tag.
    #[track_caller]
    pub fn assert_appended_tagged(&self, key: &str, value: &str) -> &Self {
        let appended = self.appended();
        let tagged = appended.iter().any(|event| {
            event
                .tags
                .iter()
                .any(|tag| tag.key.as_str() == key && tag.value.as_str() == value)
        });
        assert!(
            tagged,
            "expected an appended event tagged {key}={value}, but the application appended {}",
            described(&appended)
        );
        self
    }

    /// Checks that the application appended nothing.
    ///
    /// # Panics
    ///
    /// Panics if it appended an event.
    #[track_caller]
    pub fn assert_nothing_appended(&self) -> &Self {
        let appended = self.appended();
        assert!(
            appended.is_empty(),
            "expected nothing appended, but the application appended {}",
            described(&appended)
        );
        self
    }
}
