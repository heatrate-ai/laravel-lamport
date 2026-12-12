//! Checked names: contexts, events, tags, and append ids.

use lamport::{ContextName, Error, EventName, Tag, TagKey};

fn invalid(result: lamport::Result<impl std::fmt::Debug>) -> String {
    match result {
        Err(Error::Invalid(message)) => message,
        other => panic!("expected an invalid-input error, got {other:?}"),
    }
}

#[test]
fn names_follow_one_rule() {
    assert_eq!(
        EventName::new("StudentSubscribed").unwrap().as_str(),
        "StudentSubscribed"
    );
    assert_eq!(invalid(EventName::new("")), "an event name must not be empty");
    assert_eq!(
        invalid(TagKey::new("k".repeat(256))),
        "a tag key must be at most 255 bytes, not 256"
    );
    assert_eq!(
        invalid(ContextName::new("a\nb")),
        "a context name must not contain control characters"
    );
    TagKey::new("k".repeat(255)).unwrap();
}

#[test]
fn a_tag_checks_its_key_and_its_value() {
    assert_eq!(Tag::new("course", "c1").unwrap().value.as_str(), "c1");
    assert_eq!(invalid(Tag::new("course", "")), "a tag value must not be empty");
}

#[test]
fn the_default_context_is_named_lamport() {
    assert_eq!(ContextName::default().as_str(), "lamport");
}
