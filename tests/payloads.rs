//! Payloads as Lamport stored them before the derive wrote them itself: they must still decode,
//! and the same events must still be written byte for byte the same.

use std::marker::PhantomData;
use std::time::SystemTime;

use lamport::{Error, Event, EventName, Metadata, NewEvent, Payload, Position, StoredEvent, Tag};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Level {
    Beginner,
    Advanced,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Room {
    pub building: String,
    pub floor: i8,
}

/// Its fields' types derive serde; the event itself does not.
#[derive(Debug, Clone, PartialEq, lamport::Event)]
pub struct CourseScheduled {
    #[tag]
    pub course: String,
    pub r#type: String,
    pub capacity: u32,
    pub offset: i64,
    pub fee: f64,
    pub online: bool,
    pub waitlist: Option<u32>,
    pub mentor: Option<String>,
    pub teachers: Vec<String>,
    pub level: Level,
    pub room: Room,
}

pub fn scheduled() -> CourseScheduled {
    CourseScheduled {
        course: "rust-101".into(),
        r#type: "lab \"quoted\" é ✓\n".into(),
        capacity: 30,
        offset: -7,
        fee: 12.5,
        online: true,
        waitlist: Some(5),
        mentor: None,
        teachers: vec!["ada".into(), "grace".into()],
        level: Level::Advanced,
        room: Room {
            building: "B".into(),
            floor: -1,
        },
    }
}

/// What the serde-derived `CourseScheduled` wrote for [`scheduled`].
pub const SCHEDULED: &str = r#"{"course":"rust-101","type":"lab \"quoted\" é ✓\n","capacity":30,"offset":-7,"fee":12.5,"online":true,"waitlist":5,"mentor":null,"teachers":["ada","grace"],"level":"Advanced","room":{"building":"B","floor":-1}}"#;

fn stored_as<E: Event>(json: &str) -> StoredEvent {
    StoredEvent {
        position: Position::new(1),
        name: EventName::new(E::NAME).unwrap(),
        tags: Vec::new(),
        payload: Payload::from_json(json).unwrap(),
        metadata: Metadata::default(),
        recorded_at: SystemTime::UNIX_EPOCH,
    }
}

#[test]
fn an_event_is_written_byte_for_byte_as_before() {
    assert_eq!(NewEvent::from_event(&scheduled()).unwrap().payload.as_json(), SCHEDULED);
}

#[test]
fn a_payload_stored_before_still_decodes() {
    assert_eq!(
        stored_as::<CourseScheduled>(SCHEDULED)
            .decode::<CourseScheduled>()
            .unwrap(),
        Some(scheduled())
    );
}

#[test]
fn keys_in_another_order_and_keys_the_event_lacks_still_decode() {
    let shuffled = r#"{"room":{"floor":-1,"building":"B"},"level":"Advanced","teachers":["ada","grace"],
        "mentor":null,"waitlist":5,"online":true,"fee":12.5,"offset":-7,"capacity":30,
        "type":"lab \"quoted\" é ✓\n","course":"rust-101","dropped":[1,2]}"#;

    assert_eq!(
        stored_as::<CourseScheduled>(shuffled)
            .decode::<CourseScheduled>()
            .unwrap(),
        Some(scheduled())
    );
}

/// A `CourseDefined` as serde stored it, before the event below changed.
const DEFINED: &str = r#"{"course":"rust-101","capacity":2}"#;

/// `CourseDefined` after its type and a field were renamed and two fields were added.
#[derive(Debug, PartialEq, lamport::Event)]
#[lamport(name = "CourseDefined")]
struct CourseOpened {
    #[tag]
    course: String,
    #[lamport(rename = "capacity")]
    seats: u32,
    waitlist: Option<u32>,
    #[lamport(default)]
    archived: bool,
}

fn decode_error<E: Event>(json: &str) -> String {
    match stored_as::<E>(json).decode::<E>() {
        Err(Error::Invalid(message)) => message,
        Err(other) => panic!("expected an invalid-input error, got {other:?}"),
        Ok(_) => panic!("expected `{json}` not to decode"),
    }
}

#[test]
fn a_renamed_field_reads_and_writes_its_stored_key() {
    let opened = stored_as::<CourseOpened>(DEFINED)
        .decode::<CourseOpened>()
        .unwrap()
        .unwrap();
    assert_eq!(opened.seats, 2);

    let written = NewEvent::from_event(&opened).unwrap();
    assert_eq!(
        written.payload.as_json(),
        r#"{"course":"rust-101","capacity":2,"waitlist":null,"archived":false}"#
    );
}

#[test]
fn fields_added_later_read_older_payloads_as_none_and_default() {
    let archived = r#"{"course":"rust-101","capacity":2,"waitlist":4,"archived":true}"#;

    assert_eq!(
        stored_as::<CourseOpened>(DEFINED).decode::<CourseOpened>().unwrap(),
        Some(CourseOpened {
            course: "rust-101".into(),
            seats: 2,
            waitlist: None,
            archived: false,
        })
    );
    assert_eq!(
        stored_as::<CourseOpened>(archived).decode::<CourseOpened>().unwrap(),
        Some(CourseOpened {
            course: "rust-101".into(),
            seats: 2,
            waitlist: Some(4),
            archived: true,
        })
    );
}

#[test]
fn a_missing_field_fails_with_its_name() {
    assert_eq!(
        decode_error::<CourseOpened>(r#"{"course":"rust-101"}"#),
        "the event at position 1 does not decode: the field `capacity` of `CourseDefined` is missing"
    );
}

#[test]
fn a_field_that_does_not_fit_fails_with_its_name_and_never_its_value() {
    assert_eq!(
        decode_error::<CourseOpened>(r#"{"course":"rust-101","capacity":"secret"}"#),
        "the event at position 1 does not decode: the field `capacity` of `CourseDefined` does not fit its type \
         (data error)"
    );
    assert_eq!(
        decode_error::<CourseOpened>(r#"["secret"]"#),
        "the event at position 1 does not decode: the payload of `CourseDefined` is not a JSON object"
    );
}

/// An event without fields, which serde stored as `null`.
#[derive(Debug, PartialEq, lamport::Event)]
struct RegistrationClosed;

#[test]
fn an_event_without_fields_is_stored_as_null_as_before() {
    assert_eq!(
        NewEvent::from_event(&RegistrationClosed).unwrap().payload.as_json(),
        "null"
    );
    assert_eq!(
        stored_as::<RegistrationClosed>("null")
            .decode::<RegistrationClosed>()
            .unwrap(),
        Some(RegistrationClosed)
    );
}

#[derive(Debug, lamport::Event)]
struct SeatTaken {
    #[tag]
    #[lamport(rename = "student")]
    student_id: String,
    #[tag(key = "class")]
    #[lamport(rename = "course")]
    course_id: String,
}

#[test]
fn a_renamed_tag_field_is_tagged_with_its_stored_key_unless_the_tag_names_one() {
    let taken = SeatTaken {
        student_id: "ada".into(),
        course_id: "rust-101".into(),
    };

    assert_eq!(
        NewEvent::from_event(&taken).unwrap().tags,
        [
            Tag::new("student", "ada").unwrap(),
            Tag::new("class", "rust-101").unwrap()
        ]
    );
}

/// `RegistrationClosed` after it gained fields: its events stored as `null` must still read.
#[derive(Debug, PartialEq, lamport::Event)]
#[lamport(name = "RegistrationClosed")]
struct RegistrationClosedWithReason {
    reason: Option<String>,
    #[lamport(default)]
    reopens: bool,
}

#[test]
fn an_event_stored_without_fields_reads_fields_added_since() {
    assert_eq!(
        stored_as::<RegistrationClosedWithReason>("null")
            .decode::<RegistrationClosedWithReason>()
            .unwrap(),
        Some(RegistrationClosedWithReason {
            reason: None,
            reopens: false,
        })
    );
}

#[test]
fn a_payload_holding_a_key_twice_fails_naming_the_key() {
    assert_eq!(
        decode_error::<CourseOpened>(r#"{"course":"rust-101","capacity":2,"capacity":200}"#),
        "the event at position 1 does not decode: the payload of `CourseDefined` holds the key `capacity` twice"
    );
}

#[derive(Debug, lamport::Event)]
struct FeeSet {
    #[tag]
    course: String,
    fee: f64,
}

#[test]
fn a_field_that_would_not_read_back_is_refused_when_written() {
    for fee in [f64::NAN, f64::INFINITY] {
        let written = NewEvent::from_event(&FeeSet {
            course: "rust-101".into(),
            fee,
        });

        assert_eq!(
            written.map(|event| event.payload),
            Err(Error::Invalid(
                "the field `fee` of `FeeSet` does not read back from the JSON it writes, as a float that is \
                 not finite would not"
                    .to_owned()
            ))
        );
    }
}

/// A type without serde, which a generic event only names in `PhantomData`.
#[derive(Debug, PartialEq)]
struct Online;

#[derive(Debug, PartialEq, lamport::Event)]
struct Scheduled<M> {
    #[tag]
    course: String,
    seats: u32,
    mode: PhantomData<M>,
}

#[derive(Debug, PartialEq, lamport::Event)]
struct Measured<T> {
    #[tag]
    course: String,
    value: T,
}

#[test]
fn a_generic_event_needs_serde_only_of_its_fields_types() {
    let scheduled = Scheduled::<Online> {
        course: "rust-101".into(),
        seats: 2,
        mode: PhantomData,
    };
    let measured = Measured {
        course: "rust-101".into(),
        value: 7_u32,
    };

    let scheduled_json = NewEvent::from_event(&scheduled).unwrap().payload;
    let measured_json = NewEvent::from_event(&measured).unwrap().payload;

    assert_eq!(
        scheduled_json.as_json(),
        r#"{"course":"rust-101","seats":2,"mode":null}"#
    );
    assert_eq!(
        stored_as::<Scheduled<Online>>(scheduled_json.as_json())
            .decode::<Scheduled<Online>>()
            .unwrap(),
        Some(scheduled)
    );
    assert_eq!(
        stored_as::<Measured<u32>>(measured_json.as_json())
            .decode::<Measured<u32>>()
            .unwrap(),
        Some(measured)
    );
}
