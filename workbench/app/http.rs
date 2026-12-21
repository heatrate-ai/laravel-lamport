//! The handlers of the courses' routes.

use lamport::config::Lamport;
use lamport::{
    Actor, CommandId, ContextName, CorrelationId, Criterion, Position, Store, StoredEvent, Tag, TraceParent,
};
use laravel::Error;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::ValidRequest;
use serde_json::{Value, json};

use crate::workbench::auth::Student;
use crate::workbench::commands::{DefineCourse, Subscribe};
use crate::workbench::events::StudentSubscribed;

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
        email: student.email.into(),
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

/// Lists what happened to a course, in order, with who did it: the user, their request, the
/// command, the request's trace if Laravel exports traces, and the time.
///
/// A subscription has its student's email, until the student's personal data is erased. It reads
/// the events themselves, so a subscription appears in it as soon as it is made.
///
/// # Errors
///
/// Answers `401` to a guest, since the history names people, and `422` if the course's name is not
/// one an event can have. Fails if the store does.
// ponytail: answers with the whole history, which a course's seats keep short; page through
// `Store::read`'s positions for one that grows.
pub async fn history(
    Authenticated(_student): Authenticated<Student>,
    Params(course): Params<String>,
) -> laravel::Result<Json<Vec<Value>>> {
    let course = Tag::new("course", course).map_err(|error| Error::new(StatusCode::UNPROCESSABLE_ENTITY, error))?;
    let criteria = [Criterion {
        names: Vec::new(),
        tags: vec![course],
    }];
    let store = laravel::container::resolve::<Store>().await?;
    let context = ContextName::new(&laravel::config().section::<Lamport>().default_context)?;
    let read = store.read(&context, &criteria, Position::ZERO, None).await?;

    read.events.iter().map(entry).collect::<laravel::Result<_>>().map(Json)
}

/// Returns an event as the history lists it.
///
/// # Errors
///
/// Fails if a subscription does not decode, or if the event's time is out of Laravel's range, which
/// its clock never gives.
fn entry(event: &StoredEvent) -> laravel::Result<Value> {
    let by = &event.metadata;
    let subscribed = event.decode::<StudentSubscribed>()?;
    Ok(json!({
        "event": event.name.as_str(),
        "email": subscribed.and_then(|subscribed| subscribed.email.into_known()),
        "actor": by.actor.as_ref().map(Actor::as_str),
        "correlation": by.correlation.as_ref().map(CorrelationId::as_str),
        "causation": by.causation.as_ref().map(|causation| {
            json!({ "command": causation.command.as_str(), "id": causation.id.map(CommandId::value) })
        }),
        "trace": by.trace.as_ref().map(TraceParent::as_str),
        "recorded_at": Timestamp::try_from(event.recorded_at)?.to_string(),
    }))
}
