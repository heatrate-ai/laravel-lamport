//! Defining a course.

use lamport::{Criterion, Decider, Event, EventName, Events, StoredEvent, Tag};

use crate::workbench::events::CourseDefined;

/// Defines a course with a number of seats, once.
#[lamport::command]
pub struct DefineCourse {
    pub course: String,
    pub capacity: u32,
}

/// Why a course was not defined.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CourseRefused {
    #[error("the course {0} is already defined")]
    AlreadyDefined(String),
    #[error("a course needs at least one seat")]
    NoSeats,
}

impl Decider for DefineCourse {
    const NAME: &'static str = "DefineCourse";
    /// Whether the course is defined.
    type State = bool;
    type Rejection = CourseRefused;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(CourseDefined::NAME)?],
            tags: vec![Tag::new("course", &self.course)?],
        }])
    }

    fn evolve(&self, _defined: bool, _event: &StoredEvent) -> lamport::Result<bool> {
        Ok(true)
    }

    fn decide(&self, state: &bool) -> Result<Events, CourseRefused> {
        if self.capacity == 0 {
            return Err(CourseRefused::NoSeats);
        }
        if *state {
            return Err(CourseRefused::AlreadyDefined(self.course.clone()));
        }
        Ok(Events::one(&CourseDefined {
            course: self.course.clone(),
            capacity: self.capacity,
        }))
    }
}
