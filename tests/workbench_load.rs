//! The workbench's `load`: what it leaves in the store, for the runs that measure a large one.

use lamport::{ContextName, Criterion, Event, EventName, Position, Store, StoredEvent, Tag};
use laravel::testing::prelude::*;

use crate::http_courses::{in_memory, with_database};
use crate::workbench::events::{CourseDefined, StudentSubscribed};

/// Returns the events of the default context that `criteria` select, or all of them without any.
async fn events(app: &Application, criteria: &[Criterion]) -> Vec<StoredEvent> {
    app.resolve::<Store>()
        .await
        .read(&ContextName::default(), criteria, Position::ZERO, None)
        .await
        .unwrap()
        .events
}

/// Selects the events named `name`.
fn named(name: &str) -> Criterion {
    Criterion {
        names: vec![EventName::new(name).unwrap()],
        tags: Vec::new(),
    }
}

/// Selects the events of `course`.
fn of(course: &str) -> Criterion {
    Criterion {
        names: Vec::new(),
        tags: vec![Tag::new("course", course).unwrap()],
    }
}

#[laravel::test(app = in_memory)]
async fn it_loads_as_many_events_as_asked_course_by_course(app: Application) {
    app.command("load --events 250 --course-size 10 --batch 100")
        .await
        .assert_successful()
        .assert_error_output_contains("Loaded 250 events");

    assert_eq!(events(&app, &[]).await.len(), 250);
    assert_eq!(
        events(&app, &[named(CourseDefined::NAME)]).await.len(),
        23,
        "22 courses of 11 events, and the first 8 events of one more"
    );
    let first = events(&app, &[of("load-0")]).await;
    assert_eq!(first.len(), 11, "the course and its ten students");
    let subscribed: Vec<StudentSubscribed> = first.iter().filter_map(|event| event.decode().unwrap()).collect();
    assert_eq!(subscribed.len(), 10);
    assert_eq!(subscribed[0].student, "student-0");
    assert_eq!(subscribed[0].email.known(), Some(&"student-0@example.com".to_owned()));
}

#[laravel::test(app = in_memory)]
async fn a_big_course_is_among_the_events(app: Application) {
    app.command("load --events 250 --course-size 10 --big 30")
        .await
        .assert_successful();

    assert_eq!(events(&app, &[]).await.len(), 250);
    assert_eq!(
        events(&app, &[of("load-big")]).await.len(),
        31,
        "the course and its 30 students"
    );
    assert_eq!(events(&app, &[of("load-0")]).await.len(), 11);
}

#[laravel::test(app = in_memory)]
async fn it_leaves_a_context_that_holds_events_as_it_is(app: Application) {
    app.command("load --events 20 --course-size 10")
        .await
        .assert_successful();

    app.command("load --events 20 --course-size 10")
        .await
        .assert_failed()
        .assert_error_output_contains("already holds events");

    assert_eq!(events(&app, &[]).await.len(), 20);
}

#[laravel::test(app = in_memory)]
async fn measure_times_appends_and_reads_of_the_loaded_courses(app: Application) {
    app.command("load --events 55 --course-size 10")
        .await
        .assert_successful();

    app.command("measure --appends 4 --reads 7 --courses 5")
        .await
        .assert_successful()
        .assert_output_contains("A conditional append")
        .assert_output_contains("A read of a course of 11 events");

    assert_eq!(events(&app, &[]).await.len(), 59, "each append left its event");
}

#[laravel::test(app = in_memory)]
async fn measure_refuses_to_read_courses_that_were_not_loaded(app: Application) {
    app.command("load --events 55 --course-size 10")
        .await
        .assert_successful();

    app.command("measure --appends 0 --reads 7 --courses 6")
        .await
        .assert_failed()
        .assert_error_output_contains("`load-5` holds no events");
}

#[laravel::test(app = in_memory)]
async fn measure_folds_a_course_with_a_command_that_keeps_no_snapshots(app: Application) {
    app.command("load --events 250 --course-size 10 --big 30")
        .await
        .assert_successful();

    app.command("measure --appends 0 --reads 0 --fold load-big")
        .await
        .assert_successful()
        .assert_error_output_contains("Folded the 31 events of `load-big`");

    assert_eq!(events(&app, &[]).await.len(), 250, "a fold appends nothing");
}

mod slow {
    use laravel::testing::prelude::*;

    use super::{events, of};

    fn on_postgres() -> Application {
        super::with_database("postgres")
    }

    /// An append of a thousand events, each with two tags and personal data, is one statement.
    #[laravel::test(app = on_postgres)]
    async fn it_loads_postgresql_a_thousand_events_an_append(app: Application) {
        app.command("load --events 2500 --course-size 100 --batch 1000")
            .await
            .assert_successful();

        assert_eq!(events(&app, &[]).await.len(), 2500);
        assert_eq!(events(&app, &[of("load-3")]).await.len(), 101);
    }
}
