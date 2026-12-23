//! `load`: a context filled with courses and their subscriptions, for measuring a large store.

use std::time::Instant;

use lamport::config::Lamport;
use lamport::{Append, ContextName, Metadata, NewEvent, Personal, Position, Store};
use laravel::console::{Console, command};

use crate::workbench::events::{CourseDefined, StudentSubscribed};

/// How many students there are: each subscribes to a course in every million subscriptions.
const STUDENTS: u64 = 1_000_000;

/// How many events are loaded between two lines of progress.
const PROGRESS_EVERY: u64 = 1_000_000;

/// Load the default context with courses and their subscriptions, for measuring a large store.
///
/// The courses are `load-0`, `load-1`, and so on, each defined and then subscribed to by its
/// students, and the context must be empty. The events are appended as they are, without running
/// the commands, so the read models know nothing of them until a worker or `lamport:replay`
/// applies them.
#[command("load")]
pub async fn load(
    /// How many events to append, in all.
    #[arg(long, default_value_t = 10_000_000)]
    events: u64,
    /// How many students subscribe to each course.
    #[arg(long, default_value_t = 100)]
    course_size: u32,
    /// How many subscriptions the course `load-big` has, among the events; 0 leaves it out.
    #[arg(long, default_value_t = 0)]
    big: u64,
    /// How many events each append holds.
    #[arg(long, default_value_t = 1000, value_parser = laravel::console::clap::value_parser!(u32).range(1..))]
    batch: u32,
    console: &mut Console,
) -> laravel::Result<u8> {
    let store = laravel::container::resolve::<Store>().await?;
    let context = ContextName::new(&laravel::config().section::<Lamport>().default_context)?;
    let held = store.read(&context, &[], Position::ZERO, Some(1)).await?;
    if !held.events.is_empty() {
        console.error(format!(
            "The context `{context}` already holds events. Load an empty one."
        ));
        return Ok(1);
    }

    let size = u64::from(course_size);
    let big_course = (big > 0).then(|| course("load-big".to_owned(), big, 0));
    let courses = (0_u64..).flat_map(|number| course(format!("load-{number}"), size, big + number * size));
    let mut stream = big_course
        .into_iter()
        .flatten()
        .chain(courses)
        .take(usize::try_from(events).unwrap_or(usize::MAX));

    let started = Instant::now();
    let mut loaded = 0_u64;
    loop {
        let events: Vec<NewEvent> = stream.by_ref().take(batch as usize).collect::<lamport::Result<_>>()?;
        if events.is_empty() {
            break;
        }
        let appended = events.len() as u64;
        store
            .append(
                &context,
                &Append {
                    events,
                    condition: None,
                    metadata: Metadata::default(),
                    id: None,
                },
            )
            .await?;
        if (loaded + appended) / PROGRESS_EVERY > loaded / PROGRESS_EVERY {
            console.step(format!(
                "{} events after {} s...",
                loaded + appended,
                started.elapsed().as_secs()
            ));
        }
        loaded += appended;
    }

    let elapsed = started.elapsed();
    let rate = u128::from(loaded) * 1000 / elapsed.as_millis().max(1);
    console.info(format!(
        "Loaded {loaded} events in {} s, {rate} a second.",
        elapsed.as_secs()
    ));
    Ok(0)
}

/// Returns the events of a course: its definition, then `size` subscriptions, by the students
/// from `first_student` on.
fn course(name: String, size: u64, first_student: u64) -> impl Iterator<Item = lamport::Result<NewEvent>> {
    let defined = NewEvent::from_event(&CourseDefined {
        course: name.clone(),
        capacity: u32::try_from(size).unwrap_or(u32::MAX),
    });
    let subscribed = (first_student..first_student + size).map(move |student| {
        let student = format!("student-{}", student % STUDENTS);
        NewEvent::from_event(&StudentSubscribed {
            course: name.clone(),
            email: Personal::from(format!("{student}@example.com")),
            student,
        })
    });
    std::iter::once(defined).chain(subscribed)
}
