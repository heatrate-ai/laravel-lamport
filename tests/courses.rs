//! The courses domain the command tests run: a course with seats, and students subscribing.

use std::fmt;

use lamport::{Command, Criterion, EventName, Events, StoredEvent, Tag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, lamport::Event)]
pub struct CourseDefined {
    #[tag]
    pub course: String,
    pub capacity: usize,
}

#[derive(Debug, Serialize, Deserialize, lamport::Event)]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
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
pub struct Seats {
    pub capacity: Option<usize>,
    pub taken: usize,
}

/// Subscribes a student. `names` are the event names its criteria select, to make it buggy.
pub struct Subscribe {
    pub course: &'static str,
    pub student: &'static str,
    pub names: &'static [&'static str],
}

pub fn subscribe(student: &'static str) -> Subscribe {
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

pub fn defined(course: &str, capacity: usize) -> CourseDefined {
    CourseDefined {
        course: course.into(),
        capacity,
    }
}

pub fn subscribed(student: &str) -> StudentSubscribed {
    StudentSubscribed {
        course: "c1".into(),
        student: student.into(),
    }
}
