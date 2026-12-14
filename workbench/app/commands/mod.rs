//! The courses' commands, run against Lamport's event store.

mod define_course;
mod subscribe;

pub use define_course::DefineCourse;
pub use subscribe::Subscribe;
