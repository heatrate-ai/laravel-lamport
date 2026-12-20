//! Checked names: contexts, events, tags, append ids, and trace parents.

use lamport::{ContextName, Error, EventName, Tag, TagKey, TraceParent};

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

#[test]
fn a_trace_parent_is_a_w3c_traceparent_of_version_00() {
    let sampled = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    assert_eq!(TraceParent::new(sampled).unwrap().to_string(), sampled);

    for other in [
        "",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-more",
        "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e473-600f067aa0ba902b7-01",
        "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-0é",
    ] {
        assert_eq!(
            invalid(TraceParent::new(other)),
            "a trace parent must be a W3C `traceparent` of version 00",
            "{other}"
        );
    }
}
