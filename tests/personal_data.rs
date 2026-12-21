//! Personal data kept apart from events in the context's own database, and merged back on reads.

use std::sync::{Arc, Mutex};

use lamport::{
    Append, AppendId, ContextName, Error, NewEvent, Personal, Position, ProcessorName, Snapshots, Store, StoredEvent,
};

use crate::support::{event, tagged};

/// A student's registration for a course, with the student's email as personal data.
#[lamport::event]
#[derive(PartialEq)]
pub struct StudentRegistered {
    #[tag]
    pub course: String,
    #[tag]
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}

/// Returns the registration of `student`, with the email `email`, for the course `c1`.
pub fn registered(student: &str, email: &str) -> StudentRegistered {
    StudentRegistered {
        course: "c1".to_owned(),
        student: student.to_owned(),
        email: email.to_owned().into(),
    }
}

/// Returns an append of `events`.
fn appending(events: &[StudentRegistered]) -> Append {
    Append {
        events: events
            .iter()
            .map(|event| NewEvent::from_event(event).unwrap())
            .collect(),
        ..Append::default()
    }
}

/// Appends Ada's and Bob's registrations, with the definition of the course between them.
pub async fn ada_and_bob(store: &Store, context: &ContextName) {
    let defined = Append {
        events: vec![event("CourseDefined", &[("course", "c1")])],
        ..Append::default()
    };
    for append in [
        appending(&[registered("ada", "ada@example.com")]),
        defined,
        appending(&[registered("bob", "bob@example.com")]),
    ] {
        assert_eq!(store.append(context, &append).await.map(|_| ()), Ok(()));
    }
}

/// Returns the registrations among `events`, decoded.
fn registrations(events: &[StoredEvent]) -> Vec<StudentRegistered> {
    events
        .iter()
        .filter_map(|event| event.decode::<StudentRegistered>().unwrap())
        .collect()
}

fn ada_and_bob_registered() -> Vec<StudentRegistered> {
    vec![
        registered("ada", "ada@example.com"),
        registered("bob", "bob@example.com"),
    ]
}

async fn a_read_merges_personal_data_back(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;

    let read = store
        .read(&context, &[tagged(&[("course", "c1")])], Position::new(0), None)
        .await
        .unwrap();

    assert_eq!(read.events.len(), 3);
    assert_eq!(registrations(&read.events), ada_and_bob_registered());
}

async fn a_read_from_a_snapshot_merges_personal_data_back(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;
    let criteria = [tagged(&[("course", "c1")])];
    let key = Snapshots::<u32>::version(1).key(&context, "Enroll", &criteria);

    let read = store.read_from_snapshot(&context, &criteria, &key).await.unwrap();

    assert_eq!(registrations(&read.selection.events), ada_and_bob_registered());
}

async fn a_processor_reads_personal_data_back(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;
    let applied = Arc::new(Mutex::new(Vec::new()));
    let processor = ProcessorName::new("Roster").unwrap();

    let batch = store
        .process(&context, &processor, &[], 10, None, {
            let applied = Arc::clone(&applied);
            async move |events: &[&StoredEvent]| {
                let events: Vec<StoredEvent> = events.iter().map(|&event| event.clone()).collect();
                applied.lock().unwrap().extend(registrations(&events));
                Ok::<_, String>(())
            }
        })
        .await;

    assert_eq!(batch.map(|_| ()), Ok(()));
    assert_eq!(*applied.lock().unwrap(), ada_and_bob_registered());
}

async fn a_repeated_append_must_repeat_its_personal_data(store: Store) {
    let context = ContextName::default();
    let with_id = |email: &str| Append {
        id: Some(AppendId::new("register-ada").unwrap()),
        ..appending(&[registered("ada", email)])
    };
    let first = store.append(&context, &with_id("ada@example.com")).await;

    let repeated = store.append(&context, &with_id("ada@example.com")).await;
    let changed = store.append(&context, &with_id("ada@example.org")).await;

    assert_eq!(repeated, first);
    assert_eq!(
        changed,
        Err(Error::Invalid(
            "the append id register-ada was used before for other events".to_owned()
        ))
    );
}

macro_rules! on_both_engines {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(
                #[tokio::test]
                async fn $name() {
                    super::$name(lamport::Store::memory()).await;
                }
            )*
        }

        mod slow {
            $(
                #[laravel::test(app = crate::support::create)]
                async fn $name(_app: laravel::Application) {
                    super::$name(crate::support::postgres()).await;
                }
            )*
        }

        mod on_another_connection {
            mod slow {
                $(
                    #[laravel::test(app = crate::support::create)]
                    async fn $name(app: laravel::Application) {
                        super::super::$name(crate::personal_apart::slow::store(&app).await).await;
                        crate::personal_apart::slow::drop_personal_tables().await;
                    }
                )*
            }
        }
    };
}

on_both_engines!(
    a_read_merges_personal_data_back,
    a_read_from_a_snapshot_merges_personal_data_back,
    a_processor_reads_personal_data_back,
    a_repeated_append_must_repeat_its_personal_data,
);

mod kept {
    mod slow {
        use lamport::{ContextName, Error, Position};
        use laravel::db;

        use super::super::ada_and_bob;
        use crate::support::tagged;

        #[laravel::test(app = crate::support::create)]
        async fn personal_data_is_kept_apart_and_only_events_with_some_refer_to_it(_app: laravel::Application) {
            ada_and_bob(&crate::support::postgres(), &ContextName::default()).await;

            let events = db::query!(
                "SELECT e.payload::text, p.subject_key, p.subject_value, p.fields::text \
                 FROM lamport_events e LEFT JOIN lamport_personal p ON p.reference = e.reference \
                 ORDER BY e.position"
            )
            .select_as::<(String, Option<String>, Option<String>, Option<String>)>()
            .await
            .unwrap();

            let ada = |student: &str, email: &str| {
                (
                    format!(r#"{{"course":"c1","student":"{student}"}}"#),
                    Some("student".to_owned()),
                    Some(student.to_owned()),
                    Some(format!(r#"{{"email":"{email}"}}"#)),
                )
            };
            assert_eq!(
                events,
                [
                    ada("ada", "ada@example.com"),
                    ("{}".to_owned(), None, None, None),
                    ada("bob", "bob@example.com"),
                ]
            );
        }

        #[laravel::test(app = crate::support::create)]
        async fn personal_data_missing_although_its_subject_was_not_erased_fails_the_read(_app: laravel::Application) {
            let (store, context) = (crate::support::postgres(), ContextName::default());
            ada_and_bob(&store, &context).await;
            db::query!("DELETE FROM lamport_personal WHERE subject_value = 'bob'")
                .statement()
                .await
                .unwrap();

            let read = store
                .read(&context, &[tagged(&[("course", "c1")])], Position::new(0), None)
                .await
                .unwrap();

            let decoded: Vec<_> = read
                .events
                .iter()
                .map(|event| event.decode::<super::super::StudentRegistered>().map(|_| ()))
                .collect();
            assert_eq!(
                decoded,
                [
                    Ok(()),
                    Ok(()),
                    Err(Error::Invalid(
                        "the event at position 2 does not decode: the personal field `email` of \
                         `StudentRegistered` is missing, although its subject `student` was not erased"
                            .to_owned()
                    )),
                ]
            );
        }
    }
}
