//! The courses' events, kept in Lamport's event store.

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
}
