//! `fake`: a memory store in place of an application's own, and what was appended to it.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use lamport_commands::Worked;
use lamport_core::{Append, ContextName, Decider, Event, Events, Limits, Position, StoredEvent, SubmittedCommand};
use lamport_store::Store;
use laravel::Application;

use super::{at_once, describe, described};
use crate::config::Lamport;

/// Swaps a memory [`Store`] into `app` for this test, and returns a handle to check it.
///
/// Every command the application runs afterwards, from a handler or with
/// [`RunsCommands::lamport_command`](super::RunsCommands::lamport_command), reads and appends
/// in memory. Other applications keep their stores. Call it before the requests or commands
/// that use the store. The fake has the [limits](Limits) the application configures. The
/// assertions look at the application's default context.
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
    let config = app.config().get::<Lamport>();
    let store = Store::memory()
        .__with_clock(crate::foundation::laravel_clock)
        .with_limits(config.map_or_else(Limits::default, |config| config.limits));
    app.swap(store.clone());
    let context = config.map_or_else(ContextName::default, |config| {
        ContextName::new(config.default_context.as_str())
            .unwrap_or_else(|error| panic!("the default context cannot be faked: {error}"))
    });
    StoreFake {
        app: app.clone(),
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
    app: Application,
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
            ..Append::default()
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

    /// Checks that the user whose id is `actor` appended an event of type `E`.
    ///
    /// Pass the id as your user type has it, such as `user.id`. An event is by the user who sent
    /// the request, or who submitted the durable command, if the route has the middleware
    /// [`Record`](crate::http::Record); any other is by no one. For the rest of an event's
    /// [`Metadata`](crate::Metadata), look at [`appended`](StoreFake::appended).
    ///
    /// # Panics
    ///
    /// Panics if no appended `E` is by `actor`.
    #[track_caller]
    pub fn assert_appended_by<E: Event>(&self, actor: impl fmt::Display) -> &Self {
        let actor = actor.to_string();
        let appended = self.appended();
        let by_actor = appended.iter().any(|event| {
            let by = event.metadata.actor.as_ref();
            event.name.as_str() == E::NAME && by.is_some_and(|by| by.as_str() == actor)
        });
        assert!(
            by_actor,
            "expected a `{}` appended by {actor}, but the application appended {}",
            E::NAME,
            attributed(&appended)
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

    /// Returns the commands the application submitted to the default context's inbox, in the
    /// order they were submitted, each with where it stands.
    #[must_use]
    pub fn submitted(&self) -> Vec<SubmittedCommand> {
        self.store.__memory_submitted(&self.context).unwrap_or_default()
    }

    /// Checks that the application submitted a command of type `C`.
    ///
    /// # Panics
    ///
    /// Panics if no submitted command is a `C`.
    #[track_caller]
    pub fn assert_submitted<C: Decider>(&self) -> &Self {
        let submitted = self.submitted();
        assert!(
            submitted.iter().any(|command| command.name.as_str() == C::NAME),
            "expected a submitted `{}`, but the application submitted {}",
            C::NAME,
            listed(&submitted)
        );
        self
    }

    /// Checks that the application submitted a command of type `C` under the idempotency key
    /// `key`.
    ///
    /// # Panics
    ///
    /// Panics if no `C` was submitted under `key`.
    #[track_caller]
    pub fn assert_submitted_with_key<C: Decider>(&self, key: &str) -> &Self {
        let submitted = self.submitted();
        assert!(
            submitted
                .iter()
                .any(|command| command.name.as_str() == C::NAME && command.key.as_str() == key),
            "expected `{}` submitted under {key}, but the application submitted {}",
            C::NAME,
            listed(&submitted)
        );
        self
    }

    /// Works the default context's durable commands, as a worker would, until none is
    /// available, and returns each attempt.
    ///
    /// A command whose attempt fails waits its backoff, by Laravel's clock, before it is
    /// available again: travel in time to work it again, or set `LAMPORT_COMMAND_MAX_ATTEMPTS`
    /// to 1 to make its first failure dead.
    ///
    /// # Panics
    ///
    /// Panics if working a command fails, which only the store failing does.
    pub async fn work(&self) -> Vec<Worked> {
        let context = self.context.as_str().to_owned();
        let worked = self
            .app
            .scope(async move || {
                let mut worked = Vec::new();
                while let Some(attempt) = crate::work().context(context.as_str()).await? {
                    worked.push(attempt);
                }
                Ok::<_, lamport_core::Error>(worked)
            })
            .await;
        worked.unwrap_or_else(|error| panic!("working the inbox failed: {error}"))
    }

    /// Checks that a command of type `C` is dead, with a dead letter.
    ///
    /// # Panics
    ///
    /// Panics if no `C` has a dead letter.
    #[track_caller]
    pub fn assert_dead_lettered<C: Decider>(&self) -> &Self {
        let dead = at_once(self.store.dead_letters(&self.context))
            .unwrap_or_else(|error| panic!("the memory store failed to list its dead letters: {error}"));
        if dead.iter().any(|letter| letter.name.as_str() == C::NAME) {
            return self;
        }
        assert!(
            !dead.is_empty(),
            "expected a dead `{}`, but no command is dead",
            C::NAME
        );
        let dead: Vec<String> = dead
            .iter()
            .map(|letter| format!("`{}` {} ({})", letter.name, letter.command, letter.error))
            .collect();
        panic!(
            "expected a dead `{}`, but the dead commands are {}",
            C::NAME,
            dead.join(", ")
        );
    }
}

/// Describes stored events for a failure message, each with who appended it, or says there are none.
fn attributed(events: &[StoredEvent]) -> String {
    if events.is_empty() {
        return described(events);
    }
    events
        .iter()
        .map(|event| match &event.metadata.actor {
            Some(actor) => format!("{} by {actor}", describe(event)),
            None => format!("{} by no one", describe(event)),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Describes submitted commands for a failure message, or says there are none.
fn listed(submitted: &[SubmittedCommand]) -> String {
    if submitted.is_empty() {
        return "nothing".to_owned();
    }
    submitted
        .iter()
        .map(|command| format!("`{}` under {} ({})", command.name, command.key, command.status))
        .collect::<Vec<_>>()
        .join(", ")
}
