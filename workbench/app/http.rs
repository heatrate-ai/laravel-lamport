//! The handlers of the courses' routes.

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::validation::ValidRequest;
use serde_json::{Value, json};

use crate::workbench::auth::Student;
use crate::workbench::commands::{DefineCourse, Subscribe};

/// A course to define.
#[laravel::input]
#[validate(anyone)]
pub struct NewCourse {
    #[validate(required, max_length(100))]
    pub course: String,
    pub capacity: u32,
}

/// Defines a course.
///
/// With an `Idempotency-Key` header, a repeat under the key is answered as the first request was,
/// and defines nothing.
///
/// # Errors
///
/// Answers `422` if the course exists or has no seats.
pub async fn define(input: ValidRequest<NewCourse>) -> laravel::Result<(StatusCode, Json<Value>)> {
    let (input, request) = input.into_parts();
    let mut execution = lamport::execute(DefineCourse {
        course: input.course.clone(),
        capacity: input.capacity,
    });
    if let Some(key) = request.header("idempotency-key") {
        execution = execution.idempotency_key(key);
    }
    execution.await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({ "course": input.course, "capacity": input.capacity })),
    ))
}

/// Subscribes the student who sends the request.
///
/// With an `Idempotency-Key` header, the subscription is accepted into Lamport's inbox and
/// carried out by a worker: the answer is `202` with the command's id and status, and a repeat
/// under the key answers with where that command stands now.
///
/// # Errors
///
/// Answers `401` to a guest, and `422` if the course is missing or full, if the student is already
/// subscribed, or if the key was used for another subscription.
pub async fn subscribe(
    Authenticated(student): Authenticated<Student>,
    Params(course): Params<String>,
    request: Request,
) -> laravel::Result<(StatusCode, Json<Value>)> {
    let command = Subscribe {
        course: course.clone(),
        student: student.name.clone(),
    };
    if let Some(key) = request.header("idempotency-key") {
        let submitted = lamport::submit(command, key).await?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "command": submitted.id.value(), "status": submitted.status.to_string() })),
        ));
    }
    lamport::execute(command).await?;

    Ok((
        StatusCode::CREATED,
        Json(json!({ "course": course, "student": student.name })),
    ))
}

/// Lists the students subscribed to a course, in the order they subscribed.
///
/// The list is a read model, so a subscription appears in it shortly after it is made, once a
/// queue worker has applied it.
///
/// # Errors
///
/// Fails if the database does.
pub async fn roster(Params(course): Params<String>) -> laravel::Result<Json<Vec<String>>> {
    let students = db::table("course_roster")
        .filter(col("course").eq(course))
        .order_by("id")
        .pluck("student")
        .await?;

    Ok(Json(students))
}
