//! What becomes of an append, decided the same way by every engine.
//!
//! An engine locks the context, reads its head, the receipt of an earlier append by the same actor
//! under the same identifier, and whether stored events violate the condition. It then asks
//! [`decide`] and writes what it is told. Keeping the rules here keeps the engines alike.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use crate::criteria::{Condition, Criterion};
use crate::event::{Appended, NewEvent};
use crate::limits::Limits;
use crate::metadata::Metadata;
use crate::names::{AppendId, Position};
use crate::personal::{check_tags, merge};
use crate::{Error, Result};

/// An append: events to add to a context, unless the condition fails.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Append {
    /// The events to add, in order.
    pub events: Vec<NewEvent>,
    /// What must hold for the events to be added. `None` adds them whatever was appended before.
    pub condition: Option<Condition>,
    /// What the events are stored with: who makes the append, and what led to it.
    pub metadata: Metadata,
    /// The identifier under which the metadata's actor makes the append at most once.
    ///
    /// An append they repeat under the same identifier is answered with the positions the first
    /// one got, and the events keep the first one's metadata. Anonymous appends share their
    /// identifiers, as if one actor made them all.
    pub id: Option<AppendId>,
}

/// What an engine is to do with an append.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Store the append's events from `first` on, one position each, and its receipt if it has
    /// an identifier.
    Accept(Appended),
    /// Store nothing: the actor made an append under the same identifier before, and it got these
    /// positions.
    Repeat(Appended),
}

impl Decision {
    /// Returns the positions the caller is answered with.
    #[must_use]
    pub const fn appended(self) -> Appended {
        match self {
            Self::Accept(appended) | Self::Repeat(appended) => appended,
        }
    }
}

/// An earlier append by the same actor, under the same identifier as the one being decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Earlier {
    /// The positions the earlier append got.
    pub appended: Appended,
    /// Whether the earlier append stored the same events: names, tags, payloads, and personal
    /// data, in order. Personal tags are not compared: their values are personal data already.
    pub same_events: bool,
}

/// Decides an append to a context whose next position is `head`.
///
/// `earlier` describes an earlier append under the append's identifier, if there was one. An
/// engine finds its events at the earlier positions. `violated_by_stored` says whether stored
/// events violate the condition; the engine need not ask the database when the condition's
/// criteria select everything, as the head alone answers that.
///
/// The rules apply in order: a repeated identifier is answered with the earlier positions, even
/// if the condition fails or the events are over `limits` by now, and refused if the earlier
/// append had other events; an event over `limits`, or with a personal tag out of place, is
/// refused; a marker past the head is refused;
/// a violated condition fails the append; otherwise the events get the positions from `head` on.
///
/// # Errors
///
/// Returns [`Error::ConditionFailed`] if the condition fails, [`Error::Invalid`] if its marker
/// is past the head, an event is over `limits` or has a personal tag out of place, or its actor
/// used the identifier before for other events, and [`Error::Internal`] if the positions would overflow.
// ponytail: one append per decision; decide a batch here if group commit is added (Lamport's
// append.rs).
pub fn decide(
    head: Position,
    earlier: Option<Earlier>,
    violated_by_stored: bool,
    append: &Append,
    limits: Limits,
) -> Result<Decision> {
    if let Some(earlier) = earlier {
        if !earlier.same_events {
            let id = append.id.as_ref().map_or("", AppendId::as_str);
            return Err(Error::Invalid(format!(
                "the append id {id} was used before for other events"
            )));
        }
        return Ok(Decision::Repeat(earlier.appended));
    }
    limits.check(&append.events)?;
    for event in append.events.iter().filter(|event| !event.personal.is_empty()) {
        merge(&event.payload, &event.personal, &[])?;
    }
    for event in &append.events {
        check_tags(event)?;
    }
    if let Some(Condition { marker, criteria }) = &append.condition {
        if *marker > head {
            return Err(Error::Invalid(format!(
                "the condition's marker {marker} is past the head {head}"
            )));
        }
        let violated = if Criterion::select_everything(criteria) {
            *marker < head
        } else {
            violated_by_stored
        };
        if violated {
            return Err(Error::ConditionFailed);
        }
    }
    let count = u64::try_from(append.events.len()).map_err(|error| crate::internal_err!("too many events: {error}"))?;
    let Some(next) = head.value().checked_add(count) else {
        crate::internal!("an append of {count} events from {head} needs positions past u64::MAX");
    };
    Ok(Decision::Accept(Appended {
        first: head,
        next: Position::new(next),
    }))
}

#[cfg(test)]
mod tests {
    use super::{Append, Decision, Earlier, decide};
    use crate::Error;
    use crate::criteria::{Condition, Criterion};
    use crate::event::{Appended, NewEvent, Payload};
    use crate::limits::Limits;
    use crate::names::{AppendId, EventName, Position, Tag};
    use crate::personal::PersonalEntry;
    #[cfg(feature = "personal-tags")]
    use crate::personal::PersonalTag;

    const HEAD: Position = Position::new(10);

    fn event() -> NewEvent {
        NewEvent {
            name: EventName::new("StudentSubscribed").unwrap(),
            tags: vec![Tag::new("course", "c1").unwrap()],
            payload: Payload::from_json("{}").unwrap(),
            personal: Vec::new(),
            personal_tags: Vec::new(),
        }
    }

    fn by_course() -> Vec<Criterion> {
        vec![Criterion {
            names: Vec::new(),
            tags: vec![Tag::new("course", "c1").unwrap()],
        }]
    }

    fn append(condition: Option<(u64, Vec<Criterion>)>, id: Option<&str>) -> Append {
        Append {
            events: vec![event(), event(), event()],
            condition: condition.map(|(marker, criteria)| Condition {
                marker: Position::new(marker),
                criteria,
            }),
            id: id.map(|id| AppendId::new(id).unwrap()),
            ..Append::default()
        }
    }

    fn appended(first: u64, next: u64) -> Appended {
        Appended {
            first: Position::new(first),
            next: Position::new(next),
        }
    }

    #[test]
    fn the_events_of_an_append_get_consecutive_positions_from_the_head() {
        assert_eq!(
            decide(HEAD, None, false, &append(None, None), Limits::default()),
            Ok(Decision::Accept(appended(10, 13)))
        );
        assert_eq!(
            decide(
                HEAD,
                None,
                false,
                &append(Some((10, by_course())), None),
                Limits::default()
            ),
            Ok(Decision::Accept(appended(10, 13)))
        );
    }

    #[test]
    fn an_event_with_personal_data_needs_a_payload_its_data_can_be_merged_into() {
        let numbered = NewEvent {
            payload: Payload::from_json("7").unwrap(),
            personal: vec![PersonalEntry {
                subject: Tag::new("course", "c1").unwrap(),
                fields: Payload::from_json(r#"{"email":"ada@example.com"}"#).unwrap(),
            }],
            ..event()
        };
        let append = Append {
            events: vec![event(), numbered],
            ..Append::default()
        };

        assert_eq!(
            decide(HEAD, None, false, &append, Limits::default()),
            Err(Error::Invalid(
                "the payload of an event with personal data must be a JSON object".to_owned()
            ))
        );
    }

    #[test]
    #[cfg(feature = "personal-tags")]
    fn a_personal_tag_is_kept_apart_with_a_subject_the_event_has_personal_data_of() {
        let tag = |key: &str, value: &str| Tag::new(key, value).unwrap();
        let personal = || Tag::personal("email", "ada@example.com").unwrap();
        let tagged = |tag: Tag, subject: Tag| PersonalTag { tag, subject };
        let registered = |tags: Vec<Tag>, personal_tags: Vec<PersonalTag>| NewEvent {
            tags,
            personal: vec![PersonalEntry {
                subject: tag("course", "c1"),
                fields: Payload::from_json(r#"{"email":"ada@example.com"}"#).unwrap(),
            }],
            personal_tags,
            ..event()
        };
        let decided = |event: NewEvent, limits: Limits| {
            let append = Append {
                events: vec![event],
                ..Append::default()
            };
            decide(HEAD, None, false, &append, limits).map(|_| ())
        };
        let invalid = |message: &str| Err(Error::Invalid(message.to_owned()));
        let good = || registered(vec![tag("course", "c1")], vec![tagged(personal(), tag("course", "c1"))]);

        assert_eq!(decided(good(), Limits::default()), Ok(()));
        assert_eq!(
            decided(registered(vec![personal()], Vec::new()), Limits::default()),
            invalid(
                "the event `StudentSubscribed` has the personal tag `email` among its tags; return it from `personal_tags`"
            )
        );
        assert_eq!(
            decided(
                registered(Vec::new(), vec![tagged(tag("email", "x"), tag("course", "c1"))]),
                Limits::default()
            ),
            invalid(
                "the event `StudentSubscribed` has the ordinary tag `email` among its personal tags; make it with `Tag::personal`"
            )
        );
        assert_eq!(
            decided(
                registered(Vec::new(), vec![tagged(personal(), tag("student", "s1"))]),
                Limits::default()
            ),
            invalid(
                "the subject `student` of the personal tag `email` of `StudentSubscribed` has no personal data in \
                 the event, so erasing it would leave the tag"
            )
        );
        let one_tag = Limits {
            max_tags: 1,
            ..Limits::default()
        };
        assert_eq!(
            decided(good(), one_tag),
            invalid("the event `StudentSubscribed` has 2 tags, over the limit of 1")
        );
    }

    #[test]
    fn a_violated_condition_fails_the_append() {
        assert_eq!(
            decide(
                HEAD,
                None,
                true,
                &append(Some((4, by_course())), None),
                Limits::default()
            ),
            Err(Error::ConditionFailed)
        );
    }

    #[test]
    fn a_marker_past_the_head_is_refused() {
        assert_eq!(
            decide(
                HEAD,
                None,
                false,
                &append(Some((11, by_course())), None),
                Limits::default()
            ),
            Err(Error::Invalid(
                "the condition's marker 11 is past the head 10".to_owned()
            ))
        );
    }

    #[test]
    fn a_repeated_identifier_is_answered_with_the_first_positions() {
        let first = appended(4, 7);
        let earlier = Earlier {
            appended: first,
            same_events: true,
        };
        assert_eq!(
            decide(
                HEAD,
                Some(earlier),
                true,
                &append(Some((4, by_course())), Some("a1")),
                Limits::default()
            ),
            Ok(Decision::Repeat(first))
        );
    }

    #[test]
    fn an_identifier_used_for_other_events_is_refused() {
        let earlier = Earlier {
            appended: appended(4, 7),
            same_events: false,
        };
        assert_eq!(
            decide(HEAD, Some(earlier), false, &append(None, Some("a1")), Limits::default()),
            Err(Error::Invalid(
                "the append id a1 was used before for other events".to_owned()
            ))
        );
    }

    #[test]
    fn a_condition_selecting_everything_fails_once_anything_was_appended_since_its_marker() {
        let everything = || Some((9, vec![Criterion::default()]));
        assert_eq!(
            decide(HEAD, None, false, &append(everything(), None), Limits::default()),
            Err(Error::ConditionFailed)
        );
        assert_eq!(
            decide(
                Position::new(9),
                None,
                false,
                &append(everything(), None),
                Limits::default()
            ),
            Ok(Decision::Accept(appended(9, 12)))
        );
        assert_eq!(
            decide(
                HEAD,
                None,
                false,
                &append(Some((10, Vec::new())), None),
                Limits::default()
            ),
            Ok(Decision::Accept(appended(10, 13)))
        );
        assert_eq!(
            decide(
                HEAD,
                None,
                false,
                &append(Some((9, Vec::new())), None),
                Limits::default()
            ),
            Err(Error::ConditionFailed)
        );
    }

    #[test]
    fn positions_that_would_overflow_are_an_internal_error() {
        assert!(matches!(
            decide(Position::new(u64::MAX - 1), None, false, &append(None, None), Limits::default()),
            Err(Error::Internal(message)) if message.ends_with("positions past u64::MAX")
        ));
    }
}
