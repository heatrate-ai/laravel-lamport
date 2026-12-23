//! Tags whose values are personal data: criteria select events by them, a boundary on one holds,
//! and erasing the subject frees the value.

use lamport::testing::Scenario;
use lamport::{
    Append, Condition, ContextName, Criterion, Decider, Error, Event, EventName, Events, Metadata, NewEvent, Personal,
    PersonalTag, Position, Snapshots, Store, StoredEvent, Tag,
};

const ADDRESS: &str = "ada@example.com";

/// An email address registered by a student, once.
#[lamport::event]
#[derive(PartialEq)]
pub struct EmailRegistered {
    #[tag]
    pub student: String,
    #[tag(personal, subject = "student")]
    pub email: Personal<String>,
}

/// A message, whose sender and recipient can have the same address.
#[lamport::event]
struct MessageSent {
    #[tag]
    sender: String,
    #[tag]
    recipient: String,
    #[tag(personal, subject = "sender", key = "email")]
    from: Personal<String>,
    #[tag(personal, subject = "recipient", key = "email")]
    to: Personal<String>,
}

pub fn registered(student: &str, email: &str) -> EmailRegistered {
    EmailRegistered {
        student: student.to_owned(),
        email: email.to_owned().into(),
    }
}

/// Returns a criterion selecting the events with the personal tag `email`=`address`.
fn by_email(address: &str) -> Criterion {
    Criterion {
        tags: vec![Tag::personal("email", address).unwrap()],
        ..Criterion::default()
    }
}

/// Returns an append of `event`, unless an event with `address` was appended since `marker`.
pub fn once(event: &impl Event, address: &str, marker: Position) -> Append {
    Append {
        events: vec![NewEvent::from_event(event).unwrap()],
        condition: Some(Condition {
            marker,
            criteria: vec![by_email(address)],
        }),
        ..Append::default()
    }
}

fn appending(event: &impl Event) -> Append {
    Append {
        events: vec![NewEvent::from_event(event).unwrap()],
        ..Append::default()
    }
}

fn student(name: &str) -> Tag {
    Tag::new("student", name).unwrap()
}

/// Returns the positions of the default context that `criterion` selects.
async fn selected(store: &Store, criterion: Criterion, limit: Option<usize>) -> Vec<u64> {
    let read = store
        .read(&ContextName::default(), &[criterion], Position::ZERO, limit)
        .await
        .unwrap();
    read.events.iter().map(|event| event.position.value()).collect()
}

#[test]
fn an_event_keeps_its_personal_tags_apart_from_its_other_tags() {
    let event = NewEvent::from_event(&registered("ada", ADDRESS)).unwrap();

    assert_eq!(event.tags, [student("ada")]);
    assert_eq!(
        event.personal_tags,
        [PersonalTag {
            tag: Tag::personal("email", ADDRESS).unwrap(),
            subject: student("ada"),
        }]
    );
    assert_eq!(event.payload.as_json(), r#"{"student":"ada"}"#);
    assert_eq!(event.personal[0].fields.as_json(), r#"{"email":"ada@example.com"}"#);
}

#[test]
fn an_erased_value_has_no_personal_tag() {
    let event = EmailRegistered {
        email: Personal::Erased,
        ..registered("ada", ADDRESS)
    };

    assert_eq!(event.personal_tags(), Ok(Vec::new()));
}

#[test]
fn a_personal_tag_never_shows_its_value() {
    let shown = format!("{:?}", by_email(ADDRESS));
    let refused = Tag::personal("email", "ada@example.com\n").unwrap_err().to_string();

    assert!(shown.contains("email") && !shown.contains("ada"), "{shown}");
    assert!(!refused.contains("ada"), "{refused}");
}

#[test]
fn criteria_on_a_personal_tag_have_a_snapshot_of_their_own() {
    let key = |tag: Tag| {
        let criteria = [Criterion {
            tags: vec![tag],
            ..Criterion::default()
        }];
        Snapshots::<u32>::version(1).key(&ContextName::default(), "Register", &criteria)
    };

    assert_ne!(
        key(Tag::personal("email", ADDRESS).unwrap()),
        key(Tag::new("email", ADDRESS).unwrap())
    );
}

/// Registers an address, unless it is registered.
struct RegisterEmail {
    student: &'static str,
}

impl Decider for RegisterEmail {
    const NAME: &'static str = "RegisterEmail";
    type State = bool;
    type Rejection = &'static str;

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![by_email(ADDRESS)])
    }

    fn evolve(&self, _: bool, _: &StoredEvent) -> lamport::Result<bool> {
        Ok(true)
    }

    fn decide(&self, state: &bool) -> Result<Events, &'static str> {
        if *state {
            return Err("the address is registered");
        }
        Ok(Events::one(&registered(self.student, ADDRESS)))
    }
}

#[test]
fn a_scenario_selects_events_by_their_personal_tags() {
    // Fails if the scenario finds the appended event outside the command's boundary.
    Scenario::given(Events::none())
        .when(RegisterEmail { student: "ada" })
        .then_appended(Events::one(&registered("ada", ADDRESS)));
    Scenario::given(Events::one(&registered("ada", ADDRESS)))
        .when(RegisterEmail { student: "bob" })
        .then_rejected("the address is registered");
}

async fn criteria_select_events_by_a_personal_tag(store: Store) {
    let context = ContextName::default();
    for event in [
        registered("ada", ADDRESS),
        registered("bob", "bob@example.com"),
        registered("ada", ADDRESS),
    ] {
        store.append(&context, &appending(&event)).await.unwrap();
    }
    let ordinary = Criterion {
        tags: vec![Tag::new("email", ADDRESS).unwrap()],
        ..Criterion::default()
    };
    let with = |names: &[&str], mut tags: Vec<Tag>| {
        tags.push(Tag::personal("email", ADDRESS).unwrap());
        Criterion {
            names: names.iter().map(|name| EventName::new(*name).unwrap()).collect(),
            tags,
        }
    };

    assert_eq!(selected(&store, by_email(ADDRESS), None).await, [0, 2]);
    assert_eq!(selected(&store, by_email(ADDRESS), Some(1)).await, [0]);
    assert_eq!(selected(&store, ordinary, None).await, [] as [u64; 0]);
    assert_eq!(
        selected(&store, with(&["EmailRegistered"], vec![student("ada")]), None).await,
        [0, 2]
    );
    assert_eq!(
        selected(&store, with(&[], vec![student("bob")]), None).await,
        [] as [u64; 0]
    );
    assert_eq!(
        selected(&store, with(&["Other"], Vec::new()), None).await,
        [] as [u64; 0]
    );
}

async fn a_read_from_a_snapshot_selects_events_by_a_personal_tag(store: Store) {
    let context = ContextName::default();
    store
        .append(&context, &appending(&registered("ada", ADDRESS)))
        .await
        .unwrap();
    let criteria = [by_email(ADDRESS)];
    let key = Snapshots::<u32>::version(1).key(&context, "Register", &criteria);

    let read = store.read_from_snapshot(&context, &criteria, &key, None).await.unwrap();

    let decoded = read.selection.events[0].decode::<EmailRegistered>().unwrap();
    assert_eq!(decoded, Some(registered("ada", ADDRESS)));
}

async fn an_address_registers_once(store: Store) {
    let context = ContextName::default();
    let first = store
        .append(&context, &once(&registered("ada", ADDRESS), ADDRESS, Position::ZERO))
        .await;

    let same = store
        .append(&context, &once(&registered("bob", ADDRESS), ADDRESS, Position::ZERO))
        .await;
    let other = "bob@example.com";
    let another = store
        .append(&context, &once(&registered("bob", other), other, Position::ZERO))
        .await;

    assert!(first.is_ok(), "{first:?}");
    assert_eq!(same, Err(Error::ConditionFailed));
    assert!(another.is_ok(), "{another:?}");
}

async fn erasing_a_subject_frees_its_address(store: Store) {
    let context = ContextName::default();
    let ada = once(&registered("ada", ADDRESS), ADDRESS, Position::ZERO);
    let bob = once(&registered("bob", ADDRESS), ADDRESS, Position::ZERO);
    store.append(&context, &ada).await.unwrap();
    assert_eq!(store.append(&context, &bob).await, Err(Error::ConditionFailed));

    store.erase(&student("ada"), &Metadata::default()).await.unwrap();

    assert_eq!(selected(&store, by_email(ADDRESS), None).await, [] as [u64; 0]);
    let again = store.append(&context, &bob).await;
    assert!(again.is_ok(), "{again:?}");
}

async fn an_address_two_subjects_share_stays_until_both_are_erased(store: Store) {
    let context = ContextName::default();
    let message = MessageSent {
        sender: "ada".to_owned(),
        recipient: "bob".to_owned(),
        from: ADDRESS.to_owned().into(),
        to: ADDRESS.to_owned().into(),
    };
    store.append(&context, &appending(&message)).await.unwrap();
    assert_eq!(
        selected(&store, by_email(ADDRESS), None).await,
        [0],
        "an event is selected once"
    );
    let subject = |key: &str, value: &str| Tag::new(key, value).unwrap();

    store
        .erase(&subject("sender", "ada"), &Metadata::default())
        .await
        .unwrap();
    let after_one = selected(&store, by_email(ADDRESS), None).await;
    store
        .erase(&subject("recipient", "bob"), &Metadata::default())
        .await
        .unwrap();
    let after_both = selected(&store, by_email(ADDRESS), None).await;

    assert_eq!(after_one, [0]);
    assert_eq!(after_both, [] as [u64; 0]);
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
    };
}

on_both_engines!(
    criteria_select_events_by_a_personal_tag,
    a_read_from_a_snapshot_selects_events_by_a_personal_tag,
    an_address_registers_once,
    erasing_a_subject_frees_its_address,
    an_address_two_subjects_share_stays_until_both_are_erased,
);

mod kept {
    mod slow {
        use lamport::{CommandName, ContextName, Metadata, NewSnapshot, Position, Snapshots};
        use laravel::db::{self, AssertSqlSafe};

        use super::super::{ADDRESS, appending, by_email, registered, student};

        /// Returns the default context's tables with a row that holds [`ADDRESS`].
        async fn holding_the_address() -> Vec<String> {
            let tables = db::query!(
                "SELECT table_name::text FROM information_schema.tables \
                 WHERE table_schema = current_schema() AND table_name LIKE 'lamport\\_%' ORDER BY 1"
            )
            .select_as::<String>()
            .await
            .unwrap();
            let mut holding = Vec::new();
            for table in tables {
                let sql = format!(r#"SELECT count(*) FROM "{table}" t WHERE t::text LIKE '%{ADDRESS}%'"#);
                let rows = db::transaction(async |tx| Ok(tx.query(AssertSqlSafe(sql)).scalar::<i64>().await?))
                    .await
                    .unwrap();
                if rows != Some(0) {
                    holding.push(table);
                }
            }
            holding
        }

        #[laravel::test(app = crate::support::create)]
        async fn only_the_tables_of_personal_data_hold_the_address_and_none_after_erasing(_app: laravel::Application) {
            let (store, context) = (crate::support::postgres(), ContextName::default());
            store
                .append(&context, &appending(&registered("ada", ADDRESS)))
                .await
                .unwrap();
            let criteria = vec![by_email(ADDRESS)];
            let snapshot = NewSnapshot {
                key: Snapshots::<u32>::version(1).key(&context, "Register", &criteria),
                command: CommandName::new("Register").unwrap(),
                version: 1,
                criteria,
                head: Position::new(1),
                state: "1".to_owned(),
            };
            store.write_snapshot(&context, &snapshot).await.unwrap();
            let before = holding_the_address().await;

            store.erase(&student("ada"), &Metadata::default()).await.unwrap();

            assert_eq!(before, ["lamport_personal", "lamport_personal_tags"]);
            assert_eq!(holding_the_address().await, [] as [String; 0]);
        }
    }
}

mod on_another_connection {
    mod slow {
        use lamport::{ContextName, Error, Position};
        use laravel::testing::prelude::*;

        use super::super::{ADDRESS, appending, by_email, once, registered};
        use crate::support::event;

        #[laravel::test(app = crate::support::create)]
        async fn a_personal_tag_is_refused_wherever_it_appears(app: Application) {
            let store = crate::personal_apart::slow::store(&app).await;
            let context = ContextName::default();
            let refused = Error::Invalid(
                "the personal tag `email` needs the context's personal data on the context's own connection, \
                 so an append can check it: remove the context's PERSONAL_CONNECTION, or use another context"
                    .to_owned(),
            );

            let appended = store.append(&context, &appending(&registered("ada", ADDRESS))).await;
            let checked = lamport::Append {
                events: vec![event("CourseDefined", &[])],
                ..once(&registered("ada", ADDRESS), ADDRESS, Position::ZERO)
            };
            let checked = store.append(&context, &checked).await;
            let read = store.read(&context, &[by_email(ADDRESS)], Position::ZERO, None).await;
            let left = store.read(&context, &[], Position::ZERO, None).await.unwrap();
            crate::personal_apart::slow::drop_personal_tables().await;

            assert_eq!(appended.map(|_| ()), Err(refused.clone()));
            assert_eq!(checked.map(|_| ()), Err(refused.clone()));
            assert_eq!(read.map(|_| ()), Err(refused));
            assert_eq!(left.head, Position::ZERO);
        }
    }
}

mod race {
    mod slow {
        use lamport::{ContextName, ContextTables, Error, Position, Store};
        use laravel::db;
        use laravel::testing::prelude::*;

        use super::super::{once, registered};
        use crate::support::committed::{COMMITTED, committed_database, drop_tables};

        #[laravel::test(app = crate::support::committing)]
        async fn of_twenty_students_registering_one_address_at_once_exactly_one_does(app: Application) {
            committed_database(&app).await;
            let context = ContextName::new(format!("addresses_{}", std::process::id())).unwrap();
            let tables = ContextTables {
                connection: Some(COMMITTED.to_owned()),
                ..ContextTables::new(&context).unwrap()
            };
            drop_tables(&tables).await;
            db::connection(COMMITTED)
                .unwrap()
                .transaction(async |tx| lamport::create_context_tables(tx, &tables).await)
                .await
                .unwrap();
            let store = Store::postgres([(context.clone(), tables.clone())]).unwrap();

            let mut won = Vec::new();
            for round in 0..20_u64 {
                let marker = Position::new(round);
                let address = format!("round-{round}@example.com");
                let students: Vec<_> = (0..20)
                    .map(|student| {
                        let (store, context, address) = (store.clone(), context.clone(), address.clone());
                        laravel::task::spawn(async move {
                            let event = registered(&format!("student-{student}"), &address);
                            store.append(&context, &once(&event, &address, marker)).await
                        })
                    })
                    .collect();
                let mut registered = 0;
                for student in students {
                    match student.await.unwrap() {
                        Ok(_) => registered += 1,
                        Err(Error::ConditionFailed) => {}
                        Err(other) => panic!("round {round}: unexpected {other}"),
                    }
                }
                won.push(registered);
            }
            drop_tables(&tables).await;

            assert_eq!(won, [1; 20]);
        }
    }
}
