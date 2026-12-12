//! Criteria that select events by name and tags, and the conditions appends carry.

use crate::names::{EventName, Position, Tag};

/// Selects the events that carry all of `tags` and, if `names` is not empty, one of `names`.
///
/// A list of criteria selects the events that any one of them selects. A criterion with no
/// names and no tags selects every event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Criterion {
    /// Event names, any of which matches. Empty matches every name.
    pub names: Vec<EventName>,
    /// Tags, all of which the event must carry.
    pub tags: Vec<Tag>,
}

impl Criterion {
    /// Returns whether an event named `name` and tagged `tags` is selected by this criterion.
    #[must_use]
    pub fn matches(&self, name: &EventName, tags: &[Tag]) -> bool {
        (self.names.is_empty() || self.names.contains(name)) && self.tags.iter().all(|tag| tags.contains(tag))
    }

    /// Returns whether `criteria` select every event: there are none, or one asks for nothing.
    #[must_use]
    pub fn select_everything(criteria: &[Self]) -> bool {
        criteria.is_empty()
            || criteria
                .iter()
                .any(|criterion| criterion.names.is_empty() && criterion.tags.is_empty())
    }
}

/// What must hold for an append to go ahead: no event that `criteria` select exists at or
/// after `marker`.
///
/// Criteria mean the same here as in a read: no criteria, or one that asks for nothing, select
/// every event, so the condition fails if anything was appended since the marker.
///
/// A command reads the events its criteria select together with the context's head, decides,
/// and appends with the head as the marker. The append then fails if another one added an
/// event the command would have read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// The first position at which a selected event fails the append.
    pub marker: Position,
    /// The criteria that select the events the condition is about.
    pub criteria: Vec<Criterion>,
}

#[cfg(test)]
mod tests {
    use super::Criterion;
    use crate::names::{EventName, Tag};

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
        use proptest::prelude::*;

        use super::super::Criterion;
        use crate::names::{EventName, Tag};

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
}
