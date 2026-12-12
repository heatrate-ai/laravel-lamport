//! Criteria: selecting events by name and tags.

use lamport::{Criterion, EventName, Tag};

fn name(name: &str) -> EventName {
    EventName::new(name).unwrap()
}

fn tag(key: &str, value: &str) -> Tag {
    Tag::new(key, value).unwrap()
}

fn criterion(names: &[&str], tags: &[(&str, &str)]) -> Criterion {
    Criterion {
        names: names.iter().map(|n| name(n)).collect(),
        tags: tags.iter().map(|(k, v)| tag(k, v)).collect(),
    }
}

#[test]
fn a_criterion_needs_all_its_tags_and_one_of_its_names() {
    let tags = [tag("course", "c1"), tag("student", "s1")];
    let subscribed = name("StudentSubscribed");

    assert!(criterion(&[], &[("course", "c1")]).matches(&subscribed, &tags));
    assert!(
        criterion(
            &["CourseDefined", "StudentSubscribed"],
            &[("course", "c1"), ("student", "s1")]
        )
        .matches(&subscribed, &tags)
    );
    assert!(!criterion(&["CourseDefined"], &[]).matches(&subscribed, &tags));
    assert!(!criterion(&[], &[("course", "c2")]).matches(&subscribed, &tags));
    assert!(!criterion(&[], &[("course", "c1"), ("student", "s2")]).matches(&subscribed, &tags));
}

#[test]
fn a_criterion_asking_for_nothing_selects_everything() {
    assert!(Criterion::default().matches(&name("Anything"), &[]));
    assert!(Criterion::select_everything(&[]));
    assert!(Criterion::select_everything(&[
        criterion(&["CourseDefined"], &[]),
        Criterion::default()
    ]));
    assert!(!Criterion::select_everything(&[criterion(&["CourseDefined"], &[])]));
}

mod proptest {
    use lamport::{Criterion, EventName, Tag};
    use proptest::prelude::*;

    // Small alphabets, so generated criteria and events often share names and tags.
    fn tags() -> impl Strategy<Value = Vec<Tag>> {
        prop::collection::vec(("[ab]", "[xy]"), 0..4)
            .prop_map(|pairs| pairs.into_iter().map(|(k, v)| Tag::new(k, v).unwrap()).collect())
    }

    fn names() -> impl Strategy<Value = Vec<EventName>> {
        prop::collection::vec("[AB]", 0..3)
            .prop_map(|names| names.into_iter().map(|n| EventName::new(n).unwrap()).collect())
    }

    proptest! {
        #[test]
        fn adding_a_tag_never_widens_a_criterion(
            names in names(),
            tags in tags(),
            extra in ("[ab]", "[xy]"),
            event_name in "[AB]",
            event_tags in tags(),
        ) {
            let narrow = Criterion { names: names.clone(), tags: tags.clone() };
            let mut narrower = narrow.clone();
            narrower.tags.push(Tag::new(extra.0, extra.1).unwrap());
            let event_name = EventName::new(event_name).unwrap();

            prop_assert!(!narrower.matches(&event_name, &event_tags) || narrow.matches(&event_name, &event_tags));
        }
    }
}
