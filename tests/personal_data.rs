//! Personal data kept apart from events in the context's own database, and merged back on reads.

use std::sync::{Arc, Mutex};

use lamport::{
    Append, AppendId, CommandName, ContextName, Error, Event, Metadata, NewEvent, NewSnapshot, Personal,
    PersonalDataErased, Position, ProcessorName, Snapshots, Store, StoredEvent, Tag,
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

    let read = store.read_from_snapshot(&context, &criteria, &key, None).await.unwrap();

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

/// Returns the subject `student=<name>`.
fn student(name: &str) -> Tag {
    Tag::new("student", name).unwrap()
}

/// Returns Ada's registration once her data was erased.
fn ada_erased() -> StudentRegistered {
    StudentRegistered {
        email: Personal::Erased,
        ..registered("ada", "ada@example.com")
    }
}

/// Returns the events `store`'s processor `Roster` applies in `context`, in one batch.
async fn processed(store: &Store, context: &ContextName) -> Vec<StoredEvent> {
    let applied = Arc::new(Mutex::new(Vec::new()));
    let batch = store
        .process(context, &ProcessorName::new("Roster").unwrap(), &[], 10, None, {
            let applied = Arc::clone(&applied);
            async move |events: &[&StoredEvent]| {
                applied
                    .lock()
                    .unwrap()
                    .extend(events.iter().map(|&event| event.clone()));
                Ok::<_, String>(())
            }
        })
        .await;
    assert_eq!(batch.map(|_| ()), Ok(()));
    applied.lock().unwrap().clone()
}

/// Returns the erasures among `events`, decoded.
fn erasures(events: &[StoredEvent]) -> Vec<PersonalDataErased> {
    events
        .iter()
        .filter_map(|event| event.decode::<PersonalDataErased>().unwrap())
        .collect()
}

/// Writes a snapshot of the course `c1` in `context`, at its head.
async fn snapshot_of_c1(store: &Store, context: &ContextName) -> lamport::SnapshotKey {
    let criteria = vec![tagged(&[("course", "c1")])];
    let key = Snapshots::<u32>::version(1).key(context, "Enroll", &criteria);
    let head = store.read(context, &[], Position::new(0), None).await.unwrap().head;
    let snapshot = NewSnapshot {
        key,
        command: CommandName::new("Enroll").unwrap(),
        version: 1,
        criteria,
        head,
        state: "2".to_owned(),
    };
    store.write_snapshot(context, &snapshot).await.unwrap();
    key
}

async fn an_erased_subjects_fields_read_as_erased_everywhere(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;
    let criteria = [tagged(&[("course", "c1")])];
    let key = Snapshots::<u32>::version(1).key(&context, "Enroll", &criteria);

    let erased = store.erase(&student("ada"), &Metadata::default()).await;

    let read = store.read(&context, &criteria, Position::new(0), None).await.unwrap();
    let from_snapshot = store.read_from_snapshot(&context, &criteria, &key, None).await.unwrap();
    let processed = processed(&store, &context).await;
    assert_eq!(erased, Ok(1));
    let bob = registered("bob", "bob@example.com");
    assert_eq!(registrations(&read.events), [ada_erased(), bob.clone()]);
    assert_eq!(
        registrations(&from_snapshot.selection.events),
        [ada_erased(), bob.clone()]
    );
    assert_eq!(registrations(&processed), [ada_erased(), bob]);
    assert_eq!(
        erasures(&processed),
        [PersonalDataErased {
            subject: student("ada")
        }],
        "a processor sees the erasure"
    );
}

async fn a_subjects_tag_still_selects_its_events_and_its_erasure(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;

    store.erase(&student("ada"), &Metadata::default()).await.unwrap();

    let read = store
        .read(&context, &[tagged(&[("student", "ada")])], Position::new(0), None)
        .await
        .unwrap();
    let names: Vec<&str> = read.events.iter().map(|event| event.name.as_str()).collect();
    assert_eq!(names, [StudentRegistered::NAME, PersonalDataErased::NAME]);
}

async fn a_second_erase_changes_nothing(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;
    let first = store.erase(&student("ada"), &Metadata::default()).await;
    let head = store.read(&context, &[], Position::new(0), None).await.unwrap().head;

    let second = store.erase(&student("ada"), &Metadata::default()).await;

    let read = store.read(&context, &[], Position::new(0), None).await.unwrap();
    assert_eq!(first, Ok(1));
    assert_eq!(second, Ok(0));
    assert_eq!(read.head, head, "no second erasure is appended");
    assert_eq!(head, Position::new(4));
}

async fn erasing_deletes_the_snapshots_of_each_context_that_held_the_subjects_data(store: Store) {
    let (courses, billing) = (ContextName::default(), ContextName::new("billing").unwrap());
    ada_and_bob(&store, &courses).await;
    let defined = Append {
        events: vec![event("CourseDefined", &[("course", "c1")])],
        ..Append::default()
    };
    store.append(&billing, &defined).await.unwrap();
    let (held, other) = (
        snapshot_of_c1(&store, &courses).await,
        snapshot_of_c1(&store, &billing).await,
    );
    let criteria = [tagged(&[("course", "c1")])];

    store.erase(&student("ada"), &Metadata::default()).await.unwrap();

    let held = store
        .read_from_snapshot(&courses, &criteria, &held, None)
        .await
        .unwrap();
    let other = store
        .read_from_snapshot(&billing, &criteria, &other, None)
        .await
        .unwrap();
    assert_eq!(
        held.snapshot, None,
        "a context that held Ada's data loses its snapshots"
    );
    assert_eq!(other.snapshot.map(|snapshot| snapshot.state), Some("2".to_owned()));
}

async fn a_snapshot_of_a_state_read_before_an_erase_is_not_kept(store: Store) {
    let context = ContextName::default();
    ada_and_bob(&store, &context).await;
    let criteria = vec![tagged(&[("course", "c1")])];
    let snapshot = |head| NewSnapshot {
        key: Snapshots::<u32>::version(1).key(&context, "Enroll", &criteria),
        command: CommandName::new("Enroll").unwrap(),
        version: 1,
        criteria: criteria.clone(),
        head,
        state: "2".to_owned(),
    };
    let before = store.read(&context, &[], Position::new(0), None).await.unwrap().head;
    store.erase(&student("ada"), &Metadata::default()).await.unwrap();
    let after = store.read(&context, &[], Position::new(0), None).await.unwrap().head;
    let kept = async || {
        let read = store
            .read_from_snapshot(&context, &criteria, &snapshot(before).key, None)
            .await;
        read.unwrap().snapshot.map(|snapshot| snapshot.head)
    };

    store.write_snapshot(&context, &snapshot(before)).await.unwrap();
    let stale = kept().await;
    store.write_snapshot(&context, &snapshot(after)).await.unwrap();

    assert_eq!(stale, None, "its state can hold what was erased since");
    assert_eq!(kept().await, Some(after));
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
    an_erased_subjects_fields_read_as_erased_everywhere,
    a_subjects_tag_still_selects_its_events_and_its_erasure,
    a_second_erase_changes_nothing,
    erasing_deletes_the_snapshots_of_each_context_that_held_the_subjects_data,
    a_snapshot_of_a_state_read_before_an_erase_is_not_kept,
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
