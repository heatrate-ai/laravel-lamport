//! `Scenario`: given events, when a command, then what it decided.

use std::fmt;
use std::panic::{UnwindSafe, catch_unwind};

use lamport::testing::Scenario;
use lamport::{Command, Criterion, EventName, Events, StoredEvent, Tag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, lamport::Event)]
struct CourseDefined {
    #[tag]
    course: String,
    capacity: usize,
}

#[derive(Debug, Serialize, Deserialize, lamport::Event)]
struct StudentSubscribed {
    #[tag]
    course: String,
    #[tag]
    student: String,
}

#[derive(Debug, PartialEq)]
enum Refused {
    NoCourse,
    Full,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoCourse => "no such course",
            Self::Full => "the course is full",
        })
    }
}

#[derive(Default)]
struct Seats {
    capacity: Option<usize>,
    taken: usize,
}

/// Subscribes a student. `names` are the event names its criteria select, to make it buggy.
struct Subscribe {
    course: &'static str,
    student: &'static str,
    names: &'static [&'static str],
}

fn subscribe(student: &'static str) -> Subscribe {
    Subscribe {
        course: "c1",
        student,
        names: &["CourseDefined", "StudentSubscribed"],
    }
}

impl Command for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = Seats;
    type Rejection = Refused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: self
                .names
                .iter()
                .map(|name| EventName::new(*name))
                .collect::<lamport::Result<_>>()?,
            tags: vec![Tag::new("course", self.course)?],
        }])
    }

    fn evolve(&self, mut state: Seats, event: &StoredEvent) -> lamport::Result<Seats> {
        if let Some(defined) = event.decode::<CourseDefined>()? {
            state.capacity = Some(defined.capacity);
        }
        if event.decode::<StudentSubscribed>()?.is_some() {
            state.taken += 1;
        }
        Ok(state)
    }

    fn decide(&self, state: &Seats) -> Result<Events, Refused> {
        let capacity = state.capacity.ok_or(Refused::NoCourse)?;
        if state.taken >= capacity {
            return Err(Refused::Full);
        }
        Ok(Events::one(&StudentSubscribed {
            course: self.course.into(),
            student: self.student.into(),
        }))
    }
}

fn defined(course: &str, capacity: usize) -> CourseDefined {
    CourseDefined {
        course: course.into(),
        capacity,
    }
}

fn subscribed(student: &str) -> StudentSubscribed {
    StudentSubscribed {
        course: "c1".into(),
        student: student.into(),
    }
}

fn panic_message(test: impl FnOnce() + UnwindSafe) -> String {
    let payload = catch_unwind(test).expect_err("the scenario should have failed");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
        .unwrap_or_default()
}

#[test]
fn a_command_decides_on_the_given_events() {
    Scenario::given(Events::one(&defined("c1", 1)))
        .when(subscribe("s1"))
        .then_appended(Events::one(&subscribed("s1")));
    Scenario::given(Events::one(&defined("c1", 1)).and(&subscribed("s1")))
        .when(subscribe("s2"))
        .then_rejected(Refused::Full);
}

#[test]
fn a_command_sees_only_the_given_events_its_criteria_select() {
    // Another course's subscriptions don't take this course's seats.
    let other = StudentSubscribed {
        course: "c2".into(),
        student: "s9".into(),
    };
    Scenario::given(Events::one(&defined("c1", 1)).and(&other))
        .when(subscribe("s1"))
        .then_appended(Events::one(&subscribed("s1")));
}

#[test]
fn a_decision_that_depends_on_an_unselected_event_fails_and_names_it() {
    // The criteria forget CourseDefined, so the command never learns the course exists.
    let forgetful = Subscribe {
        names: &["StudentSubscribed"],
        ..subscribe("s1")
    };

    let message = panic_message(|| {
        Scenario::given(Events::one(&defined("c1", 1)))
            .when(forgetful)
            .then_appended(Events::one(&subscribed("s1")));
    });

    assert_eq!(
        message,
        "`Subscribe` was rejected (no such course), expected it to append `StudentSubscribed` [course=c1, student=s1]. \
         The command did not see these given events, which its criteria do not select: `CourseDefined` [course=c1] at 0"
    );
}

#[test]
fn an_appended_event_outside_the_commands_criteria_fails_unless_allowed() {
    // The criteria forget StudentSubscribed, so the next run would not count this seat.
    let leaky = || Subscribe {
        names: &["CourseDefined"],
        ..subscribe("s1")
    };

    let message = panic_message(|| {
        let _ = Scenario::given(Events::one(&defined("c1", 1))).when(leaky());
    });
    assert_eq!(
        message,
        "`Subscribe` appended `StudentSubscribed` [course=c1, student=s1], which its criteria do not select, \
         so its next run would not see it. Add the event to the criteria, or call allow_outside_boundary()"
    );

    Scenario::given(Events::one(&defined("c1", 1)))
        .allow_outside_boundary()
        .when(leaky())
        .then_appended(Events::one(&subscribed("s1")));
}
