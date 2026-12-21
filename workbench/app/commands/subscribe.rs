//! Subscribing a student to a course.

use lamport::{Criterion, Decider, Event, EventName, Events, Personal, Snapshots, StoredEvent, Tag};
use serde::{Deserialize, Serialize};

use crate::workbench::events::{CourseDefined, StudentSubscribed};

/// Subscribes a student to a defined course that has a seat left, once.
///
/// It runs at once, or durably from Lamport's inbox. It keeps snapshots of a course's seats, so a
/// popular course's run folds only the subscriptions since the last one.
#[lamport::command]
pub struct Subscribe {
    pub course: String,
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}

/// What `Subscribe` knows of a course: its seats and who took them, by name only, since a snapshot
/// keeps a copy of it.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Seats {
    capacity: Option<u32>,
    students: Vec<String>,
}

/// Why a student was not subscribed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubscriptionRefused {
    #[error("there is no course {0}")]
    NoCourse(String),
    #[error("the course {0} is full")]
    Full(String),
    #[error("{student} is already subscribed to {course}")]
    AlreadySubscribed { course: String, student: String },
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
            email: self.email.clone(),
        }))
    }

    fn snapshots() -> Option<Snapshots<Seats>> {
        Some(Snapshots::version(1))
    }
}
