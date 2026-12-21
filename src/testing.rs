//! Test helpers for applications: given events, when a command, then what it appended; and
//! event processors run until caught up.
//!
//! Enable them in your tests only:
//!
//! ```toml
//! [dev-dependencies]
//! laravel-lamport = { version = "0.1", features = ["testing"] }
//! ```
//!
//! The helpers panic when an expectation fails, as `assert!` does.

use std::fmt::Write as _;
use std::time::SystemTime;

use lamport_core::{ContextName, Criterion, Decider, Events, Limits, MemoryEngine, NewEvent, Position, StoredEvent};

mod fake;
mod project;
mod run;

pub use fake::{StoreFake, fake};
pub use lamport_core::SubmittedCommand;
pub use project::{project, replay};
pub use run::{CommandRunResult, RunsCommands, TestCommandRun, concurrently};

/// A test of one command: the events that exist, the command, and what it should decide.
///
/// The command sees only the given events its criteria select, as it would against the store,
/// so a decision that depends on an event the criteria miss fails the test. An event the command
/// appends must be selected by its own criteria, or the next run of the command would not see
/// it; [`allow_outside_boundary`](Scenario::allow_outside_boundary) permits it on purpose.
///
/// # Examples
///
/// ```
/// use lamport::testing::Scenario;
/// use lamport::{Decider, Criterion, EventName, Events, StoredEvent, Tag};
///
/// #[lamport::event]
/// struct CourseDefined {
///     #[tag]
///     course: String,
/// }
///
/// #[lamport::command]
/// struct DefineCourse {
///     course: String,
/// }
///
/// impl Decider for DefineCourse {
///     const NAME: &'static str = "DefineCourse";
///     type State = bool;
///     type Rejection = &'static str;
///
///     fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
///         Ok(vec![Criterion { names: vec![EventName::new("CourseDefined")?], tags: vec![Tag::new("course", &self.course)?] }])
///     }
///
///     fn evolve(&self, _defined: bool, _event: &StoredEvent) -> lamport::Result<bool> {
///         Ok(true)
///     }
///
///     fn decide(&self, defined: &bool) -> Result<Events, &'static str> {
///         if *defined {
///             return Err("the course exists");
///         }
///         Ok(Events::one(&CourseDefined { course: self.course.clone() }))
///     }
/// }
///
/// Scenario::given(Events::none())
///     .when(DefineCourse { course: "rust-101".into() })
///     .then_appended(Events::one(&CourseDefined { course: "rust-101".into() }));
///
/// Scenario::given(Events::one(&CourseDefined { course: "rust-101".into() }))
///     .when(DefineCourse { course: "rust-101".into() })
///     .then_rejected("the course exists");
/// ```
#[derive(Debug)]
pub struct Scenario {
    given: Vec<NewEvent>,
    allow_outside_boundary: bool,
}

impl Scenario {
    /// Starts a scenario in which `events` were appended, in order, to an empty context.
    ///
    /// # Panics
    ///
    /// Panics if an event cannot be stored: a tag breaks the rule for names, or the payload
    /// does not serialize.
    #[track_caller]
    #[must_use]
    pub fn given(events: Events) -> Self {
        match events.into_new_events() {
            Ok(given) => Self {
                given,
                allow_outside_boundary: false,
            },
            Err(error) => panic!("a given event cannot be stored: {error}"),
        }
    }

    /// Lets the command append events its own criteria do not select.
    ///
    /// Such an event is invisible to the next run of the same command, which is usually a bug;
    /// use this where it is intended, such as an event other parts of the application react to.
    #[must_use]
    pub fn allow_outside_boundary(mut self) -> Self {
        self.allow_outside_boundary = true;
        self
    }

    /// Runs `command` on the given events its criteria select, and returns what it decided.
    ///
    /// # Panics
    ///
    /// Panics if the command's criteria or events are invalid, if an event fails to decode, or
    /// if the command appends an event its criteria do not select (unless allowed).
    #[track_caller]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "tests read best as `.when(Subscribe { .. })`"
    )]
    pub fn when<C: Decider>(self, command: C) -> Outcome<C> {
        let engine = MemoryEngine::default();
        let context = ContextName::default();
        let given = lamport_core::Append {
            events: self.given,
            ..lamport_core::Append::default()
        };
        // No limits: the store may hold events from when its limits were higher.
        let limits = Limits {
            max_payload_bytes: usize::MAX,
            max_tags: usize::MAX,
        };
        if let Err(error) = engine.append(&context, &given, limits, SystemTime::now()) {
            panic!("the given events cannot be appended: {error}");
        }
        let criteria = command
            .criteria()
            .unwrap_or_else(|error| panic!("`{}` has invalid criteria: {error}", C::NAME));
        let selection = engine.read(&context, &criteria, Position::ZERO, None);
        let unselected = engine
            .read(&context, &[], Position::ZERO, None)
            .events
            .iter()
            .filter(|event| !selection.events.contains(event))
            .map(describe)
            .collect();

        let mut state = C::State::default();
        for event in &selection.events {
            state = command
                .evolve(state, event)
                .unwrap_or_else(|error| panic!("`{}` failed to evolve on {}: {error}", C::NAME, describe(event)));
        }
        let decision = command.decide(&state).map(|events| {
            events
                .into_new_events()
                .unwrap_or_else(|error| panic!("`{}` decided an event that cannot be stored: {error}", C::NAME))
        });
        if let Ok(appended) = &decision
            && !self.allow_outside_boundary
            && let Some(outside) = appended.iter().find(|event| !selects(&criteria, event))
        {
            panic!(
                "`{}` appended {}, which its criteria do not select, so its next run would not see it. \
                 Add the event to the criteria, or call allow_outside_boundary()",
                C::NAME,
                describe_parts(&outside.name, &outside.tags)
            );
        }
        Outcome { decision, unselected }
    }
}

/// What a command decided in a [`Scenario`], to check with `then_*`.
#[derive(Debug)]
pub struct Outcome<C: Decider> {
    decision: Result<Vec<NewEvent>, C::Rejection>,
    /// The given events the command's criteria did not select, described for failure messages.
    unselected: Vec<String>,
}

impl<C: Decider> Outcome<C> {
    /// Checks that the command appended exactly `expected`, in order.
    ///
    /// # Panics
    ///
    /// Panics if the command was rejected or appended other events.
    #[track_caller]
    pub fn then_appended(self, expected: Events) {
        let expected = expected
            .into_new_events()
            .unwrap_or_else(|error| panic!("an expected event cannot be stored: {error}"));
        match self.decision {
            Ok(appended) if appended == expected => {}
            Ok(appended) => panic!(
                "`{}` appended {}, expected {}{}",
                C::NAME,
                list(&appended),
                list(&expected),
                hint(&self.unselected)
            ),
            Err(rejection) => panic!(
                "`{}` was rejected ({rejection}), expected it to append {}{}",
                C::NAME,
                list(&expected),
                hint(&self.unselected)
            ),
        }
    }

    /// Checks that the command was rejected with `expected`.
    ///
    /// # Panics
    ///
    /// Panics if the command appended events or was rejected otherwise.
    #[track_caller]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "tests read best as `.then_rejected(Rejection::Full)`"
    )]
    pub fn then_rejected(self, expected: C::Rejection)
    where
        C::Rejection: PartialEq,
    {
        match self.decision {
            Err(rejection) if rejection == expected => {}
            Err(rejection) => panic!(
                "`{}` was rejected ({rejection}), expected ({expected}){}",
                C::NAME,
                hint(&self.unselected)
            ),
            Ok(appended) => panic!(
                "`{}` appended {}, expected it to be rejected ({expected}){}",
                C::NAME,
                list(&appended),
                hint(&self.unselected)
            ),
        }
    }
}

fn selects(criteria: &[Criterion], event: &NewEvent) -> bool {
    Criterion::select_everything(criteria)
        || criteria
            .iter()
            .any(|criterion| criterion.__matches(&event.name, &event.tags, &event.personal_tags))
}

fn describe_parts(name: &impl std::fmt::Display, tags: &[lamport_core::Tag]) -> String {
    let mut shown = format!("`{name}`");
    if !tags.is_empty() {
        let tags: Vec<String> = tags.iter().map(|tag| format!("{}={}", tag.key, tag.value)).collect();
        let _ = write!(shown, " [{}]", tags.join(", "));
    }
    shown
}

fn describe(event: &StoredEvent) -> String {
    format!("{} at {}", describe_parts(&event.name, &event.tags), event.position)
}

fn list(events: &[NewEvent]) -> String {
    if events.is_empty() {
        return "nothing".to_owned();
    }
    events
        .iter()
        .map(|event| describe_parts(&event.name, &event.tags))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Describes stored events for a failure message, or says there are none.
fn described(events: &[StoredEvent]) -> String {
    if events.is_empty() {
        return "nothing".to_owned();
    }
    events.iter().map(describe).collect::<Vec<_>>().join(", ")
}

/// Runs `future` on the memory engine, which never waits, and returns its output.
///
/// # Panics
///
/// Panics if the future waits.
#[track_caller]
fn at_once<F: Future>(future: F) -> F::Output {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut context) {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the memory store waited, which it never does"),
    }
}

fn hint(unselected: &[String]) -> String {
    if unselected.is_empty() {
        return String::new();
    }
    format!(
        ". The command did not see these given events, which its criteria do not select: {}",
        unselected.join(", ")
    )
}
