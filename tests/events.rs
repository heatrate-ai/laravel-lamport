//! Application event types, as the store keeps them.

use std::time::SystemTime;

use lamport::{
    Error, Event, Events, Metadata, NewEvent, Payload, Personal, PersonalEntry, PersonalField, Position, StoredEvent,
    Tag,
};
use serde::{Deserialize, Serialize};

/// The hand-written implementation the derive must match.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudentSubscribed {
    pub course: String,
    pub student: String,
    pub seats_left: u32,
}

impl Event for StudentSubscribed {
    const NAME: &'static str = "StudentSubscribed";

    fn tags(&self) -> lamport::Result<Vec<Tag>> {
        Ok(vec![
            Tag::new("course", &self.course)?,
            Tag::new("student", &self.student)?,
        ])
    }

    fn encode(&self) -> lamport::Result<Payload> {
        Payload::from_json(serde_json::to_string(self).unwrap())
    }

    fn decode(payload: &Payload) -> lamport::Result<Self> {
        serde_json::from_str(payload.as_json()).map_err(|_quotes_the_payload| {
            Error::Invalid("the payload of `StudentSubscribed` does not fit its type".to_owned())
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CourseDefined {
    course: String,
}

impl Event for CourseDefined {
    const NAME: &'static str = "CourseDefined";

    fn tags(&self) -> lamport::Result<Vec<Tag>> {
        Ok(vec![Tag::new("course", &self.course)?])
    }

    fn encode(&self) -> lamport::Result<Payload> {
        Payload::from_json(serde_json::to_string(self).unwrap())
    }

    fn decode(payload: &Payload) -> lamport::Result<Self> {
        serde_json::from_str(payload.as_json()).map_err(|_quotes_the_payload| {
            Error::Invalid("the payload of `CourseDefined` does not fit its type".to_owned())
        })
    }
}

/// An event that writes its payload itself, with keys of its own and no serde.
#[derive(Debug, PartialEq)]
struct SeatReleased {
    course: String,
}

impl Event for SeatReleased {
    const NAME: &'static str = "SeatReleased";

    fn tags(&self) -> lamport::Result<Vec<Tag>> {
        Ok(vec![Tag::new("course", &self.course)?])
    }

    fn encode(&self) -> lamport::Result<Payload> {
        Payload::from_json(serde_json::json!({ "c": self.course }).to_string())
    }

    fn decode(payload: &Payload) -> lamport::Result<Self> {
        let value: serde_json::Value = serde_json::from_str(payload.as_json()).unwrap();
        let course = value["c"]
            .as_str()
            .ok_or_else(|| Error::Invalid("a released seat names its course as `c`".to_owned()))?;
        Ok(Self {
            course: course.to_owned(),
        })
    }
}

#[test]
fn an_event_is_stored_as_its_encode_writes_it_and_read_back_by_its_decode() {
    let released = SeatReleased { course: "c1".into() };

    let new = NewEvent::from_event(&released).unwrap();

    assert_eq!(new.payload.as_json(), r#"{"c":"c1"}"#);
    assert_eq!(stored(new).decode::<SeatReleased>().unwrap(), Some(released));
}

pub fn subscribed() -> StudentSubscribed {
    StudentSubscribed {
        course: "c1".into(),
        student: "s1".into(),
        seats_left: 4,
    }
}

fn stored(new: NewEvent) -> StoredEvent {
    StoredEvent {
        position: Position::new(7),
        name: new.name,
        tags: new.tags,
        payload: new.payload,
        metadata: Metadata::default(),
        recorded_at: SystemTime::UNIX_EPOCH,
    }
}

#[test]
fn a_payload_must_be_one_json_value() {
    assert_eq!(
        Payload::from_json(r#"{"capacity":2}"#).unwrap().as_json(),
        r#"{"capacity":2}"#
    );
    let refused = Err(Error::Invalid("an event payload must be one JSON value".to_owned()));
    assert_eq!(Payload::from_json("{"), refused);
    assert_eq!(Payload::from_json("1 2"), refused);
}

#[test]
fn debug_output_never_shows_the_payload() {
    let event = NewEvent {
        payload: Payload::from_json(r#"{"email":"secret@example.com"}"#).unwrap(),
        ..NewEvent::from_event(&subscribed()).unwrap()
    };
    let shown = format!("{event:?}");
    assert!(!shown.contains("secret"), "{shown}");
    assert!(shown.contains("Payload(30 bytes)"), "{shown}");
}

#[test]
fn an_event_round_trips_through_the_store_with_its_name_tags_and_payload() {
    let new = NewEvent::from_event(&subscribed()).unwrap();

    assert_eq!(new.name.as_str(), "StudentSubscribed");
    assert_eq!(
        new.tags,
        [Tag::new("course", "c1").unwrap(), Tag::new("student", "s1").unwrap()]
    );
    assert_eq!(stored(new).decode::<StudentSubscribed>().unwrap(), Some(subscribed()));
}

#[test]
fn decoding_another_event_gives_nothing() {
    let new = NewEvent::from_event(&subscribed()).unwrap();

    assert!(stored(new).decode::<CourseDefined>().unwrap().is_none());
}

#[test]
fn a_payload_that_does_not_fit_fails_without_showing_its_content() {
    let mut new = NewEvent::from_event(&subscribed()).unwrap();
    new.payload = Payload::from_json(r#"{"course":"c1","student":"secret-s1","seats_left":"many"}"#).unwrap();

    let Err(Error::Invalid(message)) = stored(new).decode::<DerivedSubscribed>() else {
        panic!("expected an invalid-input error");
    };
    assert!(
        message.starts_with(
            "the event at position 7 does not decode: the field `seats_left` of `StudentSubscribed` does not fit \
             its type (data error)"
        ),
        "{message}"
    );
    assert!(!message.contains("many") && !message.contains("secret"), "{message}");
}

#[test]
fn an_event_with_an_invalid_tag_is_refused() {
    let nameless = StudentSubscribed {
        student: String::new(),
        ..subscribed()
    };

    assert_eq!(
        NewEvent::from_event(&nameless),
        Err(Error::Invalid("a tag value must not be empty".to_owned()))
    );
}

#[test]
fn a_commands_events_are_converted_in_order_and_fail_on_the_first_bad_one() {
    let other = StudentSubscribed {
        student: "s2".into(),
        ..subscribed()
    };
    let events = Events::one(&subscribed()).and(&other).into_new_events().unwrap();
    let students: Vec<&str> = events.iter().map(|event| event.tags[1].value.as_str()).collect();
    assert_eq!(students, ["s1", "s2"]);

    let nameless = StudentSubscribed {
        student: String::new(),
        ..subscribed()
    };
    assert!(matches!(
        Events::one(&subscribed()).and(&nameless).into_new_events(),
        Err(Error::Invalid(_))
    ));
    assert_eq!(Events::none().into_new_events(), Ok(Vec::new()));
}

/// The derived twin of [`StudentSubscribed`], under the same stored name.
#[derive(Debug, Clone, PartialEq, lamport::Event)]
#[lamport(name = "StudentSubscribed")]
struct DerivedSubscribed {
    #[tag]
    course: String,
    #[tag]
    #[lamport(rename = "student")]
    student_id: String,
    #[lamport(rename = "seats_left")]
    seats: u32,
}

#[derive(Debug, lamport::Event)]
struct CourseRenamed {
    #[tag]
    course: u32,
}

#[test]
fn a_derived_event_is_stored_exactly_as_the_hand_written_one() {
    let hand_written = NewEvent::from_event(&subscribed()).unwrap();
    let derived = NewEvent::from_event(&DerivedSubscribed {
        course: "c1".into(),
        student_id: "s1".into(),
        seats: 4,
    })
    .unwrap();

    assert_eq!(derived, hand_written);
    let back = stored(hand_written).decode::<DerivedSubscribed>().unwrap().unwrap();
    assert_eq!(back.student_id, "s1");
}

#[test]
fn a_derived_event_is_named_after_its_type_and_tags_with_display() {
    let new = NewEvent::from_event(&CourseRenamed { course: 42 }).unwrap();

    assert_eq!(new.name.as_str(), "CourseRenamed");
    assert_eq!(new.tags, [Tag::new("course", "42").unwrap()]);
}

/// A student's registration, with personal data of the student.
#[lamport::event]
#[derive(PartialEq)]
struct StudentRegistered {
    #[tag]
    course: String,
    #[tag(key = "student")]
    student_id: u64,
    #[personal(subject = "student")]
    email: Personal<String>,
    #[personal(subject = "student")]
    #[lamport(rename = "name")]
    full_name: Personal<String>,
    seats_left: u32,
}

fn ada() -> StudentRegistered {
    StudentRegistered {
        course: "c1".into(),
        student_id: 42,
        email: "ada@example.com".to_owned().into(),
        full_name: "Ada Lovelace".to_owned().into(),
        seats_left: 3,
    }
}

#[test]
fn a_derived_event_lists_its_personal_fields_with_their_subjects() {
    assert_eq!(
        StudentRegistered::PERSONAL,
        [
            PersonalField {
                key: "email",
                subject: "student",
            },
            PersonalField {
                key: "name",
                subject: "student",
            },
        ]
    );
    assert_eq!(StudentSubscribed::PERSONAL, []);
}

#[test]
fn a_derived_event_keeps_its_personal_fields_out_of_its_payload() {
    let new = NewEvent::from_event(&ada()).unwrap();

    assert_eq!(
        new.payload.as_json(),
        r#"{"course":"c1","student_id":42,"seats_left":3}"#
    );
    assert_eq!(
        new.personal,
        [PersonalEntry {
            subject: Tag::new("student", "42").unwrap(),
            fields: Payload::from_json(r#"{"email":"ada@example.com","name":"Ada Lovelace"}"#).unwrap(),
        }]
    );
    assert!(!format!("{new:?}").contains("ada@"));
    assert!(!format!("{:?}", ada()).contains("ada@"));
}

#[test]
fn a_derived_event_reads_its_personal_fields_from_a_whole_payload() {
    let whole = Payload::from_json(
        r#"{"course":"c1","student_id":42,"email":"ada@example.com","name":"Ada Lovelace","seats_left":3}"#,
    )
    .unwrap();

    assert_eq!(StudentRegistered::decode(&whole), Ok(ada()));
}

#[test]
fn a_derived_event_with_an_erased_value_is_never_stored() {
    let erased = StudentRegistered {
        email: Personal::Erased,
        ..ada()
    };

    assert_eq!(
        NewEvent::from_event(&erased),
        Err(Error::Invalid(
            "the personal field `email` of `StudentRegistered` was erased, so the event can't be stored".to_owned()
        ))
    );
}

mod slow {
    /// Compiles each case with cargo, so it runs with the slow tests.
    #[test]
    fn the_derive_refuses_what_it_cannot_express() {
        trybuild::TestCases::new().compile_fail("tests/ui/derive/*.rs");
    }

    /// Compiles each case with cargo, so it runs with the slow tests.
    #[test]
    fn the_attributes_derive_debug_and_clone_and_refuse_what_they_derive_themselves() {
        let cases = trybuild::TestCases::new();
        cases.pass("tests/ui/attributes/pass/*.rs");
        cases.compile_fail("tests/ui/attributes/*.rs");
    }
}
