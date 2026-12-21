//! The courses' events, kept in Lamport's event store.

use lamport::Personal;

/// A course was defined with a number of seats.
#[lamport::event]
pub struct CourseDefined {
    #[tag]
    pub course: String,
    pub capacity: u32,
}

/// A student took a seat in a course.
#[lamport::event]
pub struct StudentSubscribed {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
    /// Kept apart from the event, until `lamport:erase student <name>` deletes it.
    #[personal(subject = "student")]
    pub email: Personal<String>,
}
