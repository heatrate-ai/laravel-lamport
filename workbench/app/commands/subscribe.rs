//! Subscribing a student to a course.

use std::fmt;

use lamport::{Criterion, Decider, Event, EventName, Events, StoredEvent, Tag};

use crate::workbench::events::{CourseDefined, StudentSubscribed};

/// Subscribes a student to a defined course that has a seat left, once.
///
/// It runs at once, or durably from Lamport's inbox.
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
}

/// What `Subscribe` knows of a course: its seats and who took them.
#[derive(Debug, Default)]
pub struct Seats {
    capacity: Option<u32>,
    students: Vec<String>,
}

/// Why a student was not subscribed.
#[derive(Debug, PartialEq, Eq)]
pub enum SubscriptionRefused {
    NoCourse(String),
    Full(String),
    AlreadySubscribed { course: String, student: String },
}

impl fmt::Display for SubscriptionRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCourse(course) => write!(f, "there is no course {course}"),
            Self::Full(course) => write!(f, "the course {course} is full"),
            Self::AlreadySubscribed { course, student } => write!(f, "{student} is already subscribed to {course}"),
        }
    }
}

impl Decider for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = Seats;
    type Rejection = SubscriptionRefused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![
                EventName::new(CourseDefined::NAME)?,
                EventName::new(StudentSubscribed::NAME)?,
            ],
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, mut state: Seats, event: &StoredEvent) -> lamport::Result<Seats> {
        if let Some(defined) = event.decode::<CourseDefined>()? {
            state.capacity = Some(defined.capacity);
        }
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            state.students.push(subscribed.student);
        }
        Ok(state)
    }

    fn decide(&self, state: &Seats) -> Result<Events, SubscriptionRefused> {
        let Some(capacity) = state.capacity else {
            return Err(SubscriptionRefused::NoCourse(self.course.clone()));
        };
        if state.students.contains(&self.student) {
            return Err(SubscriptionRefused::AlreadySubscribed {
                course: self.course.clone(),
                student: self.student.clone(),
            });
        }
        if state.students.len() >= usize::try_from(capacity).unwrap_or(usize::MAX) {
            return Err(SubscriptionRefused::Full(self.course.clone()));
        }
        Ok(Events::one(&StudentSubscribed {
            course: self.course.clone(),
            student: self.student.clone(),
        }))
    }
}
