//! The contract every engine keeps, written once against [`Store`] and run on each engine.
//!
//! The cases follow the store contract of the Lamport server's persistence layer.

use lamport::{
    Actor, Append, AppendId, Appended, Causation, CommandId, CommandName, Condition, ContextName, CorrelationId,
    Criterion, Error, EventName, Limits, Metadata, NewEvent, Payload, Position, Store, Tag, TraceParent,
};

use crate::support::{event, tagged};

/// Runs each case on every engine, as `memory::<case>` and `slow::postgres::<case>`.
///
/// Every case runs in an application, which `laravel::task::spawn` and the Postgres engine need.
macro_rules! on_every_engine {
    ($($case:ident),* $(,)?) => {
        mod memory {
            $(
                #[laravel::test(app = crate::support::bare)]
                async fn $case(_app: laravel::Application) {
                    super::$case(lamport::Store::memory()).await;
                }
            )*
        }

        mod slow {
            mod postgres {
                $(
                    #[laravel::test(app = crate::support::create)]
                    async fn $case(_app: laravel::Application) {
                        super::super::$case(crate::support::postgres()).await;
                    }
                )*
            }
        }
    };
}

on_every_engine!(
    appends_get_gap_free_positions_and_keep_their_conditions,
    concurrent_appends_to_one_context_never_share_a_position,
    concurrent_conditional_appends_accept_exactly_one_per_tag,
    an_append_made_again_under_its_id_is_answered_as_the_first_time,
    an_append_id_used_again_for_other_events_is_refused,
    the_receipt_of_an_append_gives_its_positions_in_its_context_only,
    an_append_id_belongs_to_the_actor_who_used_it,
    events_are_read_with_the_metadata_of_their_append,
    an_append_made_again_with_other_metadata_keeps_the_first,
    an_empty_append_under_an_id_keeps_its_receipt_at_the_head,
    events_are_found_by_name_and_tags_and_read_with_their_tags_and_payload,
    conditions_hold_on_what_was_appended_since_their_marker,
    events_matching_either_of_two_tag_pairs_are_read_page_by_page,
    contexts_are_apart_and_a_new_one_is_empty,
    payloads_are_read_back_as_written,
    a_repeat_is_the_same_only_if_its_payloads_are_written_the_same,
    an_event_at_the_limits_is_appended_and_one_over_them_refused,
    an_append_made_again_is_answered_whatever_the_limits_are_by_then,
);

fn context() -> ContextName {
    ContextName::default()
}

fn plain(events: Vec<NewEvent>) -> Append {
    Append {
        events,
        ..Append::default()
    }
}

fn guarded(marker: u64, criteria: Vec<Criterion>, events: Vec<NewEvent>) -> Append {
    Append {
        events,
        condition: Some(Condition {
            marker: Position::new(marker),
            criteria,
        }),
        ..Append::default()
    }
}

fn named(names: &[&str], tags: &[(&str, &str)]) -> Criterion {
    Criterion {
        names: names.iter().map(|name| EventName::new(*name).unwrap()).collect(),
        ..tagged(tags)
    }
}

async fn positions(store: &Store, criteria: &[Criterion]) -> Vec<u64> {
    store
        .read(&context(), criteria, Position::ZERO, None)
        .await
        .unwrap()
        .events
        .iter()
        .map(|event| event.position.value())
        .collect()
}

async fn head(store: &Store) -> u64 {
    store
        .read(&context(), &[], Position::ZERO, Some(0))
        .await
        .unwrap()
        .head
        .value()
}

async fn appends_get_gap_free_positions_and_keep_their_conditions(store: Store) {
    let first = store
        .append(&context(), &plain(vec![event("A", &[("k", "1")]), event("B", &[])]))
        .await
        .unwrap();
    assert_eq!((first.first.value(), first.next.value()), (0, 2));

    // An event tagged k=1 exists at 0, so a condition from 0 on fails and one from 1 on holds.
    let refused = store
        .append(
            &context(),
            &guarded(0, vec![tagged(&[("k", "1")])], vec![event("C", &[])]),
        )
        .await;
    assert_eq!(refused, Err(Error::ConditionFailed));
    let accepted = store
        .append(
            &context(),
            &guarded(1, vec![tagged(&[("k", "1")])], vec![event("C", &[])]),
        )
        .await
        .unwrap();
    assert_eq!(accepted.first.value(), 2);

    let ahead = store
        .append(
            &context(),
            &guarded(9, vec![tagged(&[("k", "1")])], vec![event("D", &[])]),
        )
        .await;
    assert_eq!(
        ahead,
        Err(Error::Invalid("the condition's marker 9 is past the head 3".to_owned()))
    );
    assert_eq!(head(&store).await, 3);
}

async fn concurrent_appends_to_one_context_never_share_a_position(store: Store) {
    let appends: Vec<_> = (0..32)
        .map(|index| {
            let store = store.clone();
            laravel::task::spawn(async move {
                let events = vec![event(&format!("E{index}"), &[]); 3];
                store.append(&context(), &plain(events)).await.unwrap().first.value()
            })
        })
        .collect();
    let mut firsts = Vec::new();
    for append in appends {
        firsts.push(append.await.unwrap());
    }
    firsts.sort_unstable();
    assert_eq!(firsts, (0..32).map(|index| index * 3).collect::<Vec<_>>());
    assert_eq!(head(&store).await, 96);
}

/// Appends that each require their tag to be unused: exactly one per tag is accepted, whatever
/// order they run in, and positions stay gap-free.
async fn concurrent_conditional_appends_accept_exactly_one_per_tag(store: Store) {
    let rounds = 6;
    for round in 0..rounds {
        let marker = head(&store).await;
        let appends: Vec<_> = (0..48)
            .map(|index| {
                let store = store.clone();
                // Four tags, twelve appends each.
                let entity = format!("{round}-{}", index % 4);
                laravel::task::spawn(async move {
                    let tags = [("entity", entity.as_str())];
                    store
                        .append(
                            &context(),
                            &guarded(marker, vec![tagged(&tags)], vec![event(&format!("E{index}"), &tags)]),
                        )
                        .await
                })
            })
            .collect();
        let mut accepted = Vec::new();
        for append in appends {
            match append.await.unwrap() {
                Ok(appended) => accepted.push(appended.first.value()),
                Err(Error::ConditionFailed) => {}
                Err(other) => panic!("unexpected {other}"),
            }
        }
        accepted.sort_unstable();
        assert_eq!(accepted, (marker..marker + 4).collect::<Vec<_>>(), "round {round}");
        for index in 0..4 {
            let entity = format!("{round}-{index}");
            assert_eq!(
                positions(&store, &[tagged(&[("entity", &entity)])]).await.len(),
                1,
                "round {round}, tag {index}"
            );
        }
    }
    assert_eq!(head(&store).await, 4 * rounds);
}

async fn an_append_made_again_under_its_id_is_answered_as_the_first_time(store: Store) {
    let once = Append {
        id: Some(AppendId::new("cmd-1").unwrap()),
        ..plain(vec![event("A", &[]), event("B", &[])])
    };

    let first = store.append(&context(), &once).await.unwrap();
    store.append(&context(), &plain(vec![event("C", &[])])).await.unwrap();
    let again = store.append(&context(), &once).await.unwrap();

    assert_eq!(first, again);
    assert_eq!(head(&store).await, 3);
}

async fn the_receipt_of_an_append_gives_its_positions_in_its_context_only(store: Store) {
    let id = AppendId::new("cmd-1").unwrap();
    let billing = ContextName::new("billing").unwrap();
    assert_eq!(store.receipt(&context(), None, &id).await, Ok(None));
    store.append(&context(), &plain(vec![event("A", &[])])).await.unwrap();

    let first = store
        .append(
            &context(),
            &Append {
                id: Some(id.clone()),
                ..plain(vec![event("B", &[]), event("C", &[])])
            },
        )
        .await
        .unwrap();

    assert_eq!(
        store.receipt(&context(), None, &id).await,
        Ok(Some(Appended {
            first: Position::new(1),
            next: Position::new(3)
        }))
    );
    assert_eq!(store.receipt(&context(), None, &id).await, Ok(Some(first)));
    assert_eq!(store.receipt(&billing, None, &id).await, Ok(None));
}

/// The same append under the same identifier is another one when another actor makes it, and the
/// anonymous appends share one scope.
async fn an_append_id_belongs_to_the_actor_who_used_it(store: Store) {
    let id = AppendId::new("cmd-1").unwrap();
    let actors = [Some(Actor::new("7").unwrap()), Some(Actor::new("8").unwrap()), None];
    let by = |actor: &Option<Actor>, name: &str| Append {
        metadata: Metadata {
            actor: actor.clone(),
            ..Metadata::default()
        },
        id: Some(id.clone()),
        ..plain(vec![event(name, &[])])
    };

    for (position, actor) in (0..).zip(&actors) {
        assert_eq!(
            store.receipt(&context(), actor.as_ref(), &id).await,
            Ok(None),
            "{actor:?} has not appended yet"
        );
        let first = store.append(&context(), &by(actor, "A")).await;
        let again = store.append(&context(), &by(actor, "A")).await;
        let other = store.append(&context(), &by(actor, "B")).await;

        let appended = Appended {
            first: Position::new(position),
            next: Position::new(position + 1),
        };
        assert_eq!((first, again), (Ok(appended), Ok(appended)), "{actor:?}");
        assert!(matches!(other, Err(Error::Invalid(_))), "{actor:?}: {other:?}");
    }

    for (position, actor) in (0..).zip(&actors) {
        let receipt = store.receipt(&context(), actor.as_ref(), &id).await.unwrap();
        assert_eq!(
            receipt.map(|appended| appended.first),
            Some(Position::new(position)),
            "{actor:?}"
        );
    }
    assert_eq!(head(&store).await, 3);
}

/// Returns metadata with every field, from the request `request`.
fn metadata(request: &str) -> Metadata {
    Metadata {
        actor: Some(Actor::new("7").unwrap()),
        correlation: Some(CorrelationId::new(request).unwrap()),
        causation: Some(Causation {
            command: CommandName::new("Subscribe").unwrap(),
            id: Some(CommandId::new(3)),
        }),
        trace: Some(TraceParent::new("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").unwrap()),
    }
}

/// Returns the metadata of each event that `criteria` select, in order.
async fn stored_metadata(store: &Store, criteria: &[Criterion]) -> Vec<Metadata> {
    let read = store.read(&context(), criteria, Position::ZERO, None).await.unwrap();
    read.events.into_iter().map(|event| event.metadata).collect()
}

async fn events_are_read_with_the_metadata_of_their_append(store: Store) {
    let complete = metadata("req-1");
    let without_inbox = Metadata {
        causation: Some(Causation {
            command: CommandName::new("DefineCourse").unwrap(),
            id: None,
        }),
        ..Metadata::default()
    };
    for (metadata, events) in [
        (&complete, vec![event("A", &[("k", "1")]), event("B", &[])]),
        (&Metadata::default(), vec![event("C", &[("k", "1")])]),
        (&without_inbox, vec![event("D", &[])]),
    ] {
        let append = Append {
            metadata: metadata.clone(),
            ..plain(events)
        };
        store.append(&context(), &append).await.unwrap();
    }

    assert_eq!(
        stored_metadata(&store, &[]).await,
        [complete.clone(), complete.clone(), Metadata::default(), without_inbox]
    );
    assert_eq!(
        stored_metadata(&store, &[tagged(&[("k", "1")])]).await,
        [complete, Metadata::default()]
    );
}

/// A client's retry is a new request, with an id and a trace of its own.
async fn an_append_made_again_with_other_metadata_keeps_the_first(store: Store) {
    let once = |metadata: Metadata| Append {
        metadata,
        id: Some(AppendId::new("cmd-1").unwrap()),
        ..plain(vec![event("A", &[])])
    };
    let retry = Metadata {
        causation: None,
        trace: None,
        ..metadata("req-2")
    };

    let first = store.append(&context(), &once(metadata("req-1"))).await;
    let again = store.append(&context(), &once(retry)).await;

    assert_eq!(again, first);
    assert_eq!(stored_metadata(&store, &[]).await, [metadata("req-1")]);
}

async fn an_empty_append_under_an_id_keeps_its_receipt_at_the_head(store: Store) {
    let id = AppendId::new("cmd-1").unwrap();
    store.append(&context(), &plain(vec![event("A", &[])])).await.unwrap();

    let empty = store
        .append(
            &context(),
            &Append {
                id: Some(id.clone()),
                ..plain(Vec::new())
            },
        )
        .await
        .unwrap();

    let at_head = Appended {
        first: Position::new(1),
        next: Position::new(1),
    };
    assert_eq!(empty, at_head);
    assert_eq!(store.receipt(&context(), None, &id).await, Ok(Some(at_head)));
    assert_eq!(head(&store).await, 1, "an empty append appends nothing");
}

async fn an_append_id_used_again_for_other_events_is_refused(store: Store) {
    let id = Some(AppendId::new("cmd-1").unwrap());
    let first = Append {
        id: id.clone(),
        ..plain(vec![event("A", &[("course", "c1")])])
    };
    store.append(&context(), &first).await.unwrap();

    for other in [
        plain(vec![event("A", &[("course", "c2")])]),
        plain(vec![event("A", &[("course", "c1")]), event("B", &[])]),
        plain(vec![NewEvent {
            payload: Payload::from_json(r#"{"seats": 1}"#).unwrap(),
            ..event("A", &[("course", "c1")])
        }]),
    ] {
        let reused = Append {
            id: id.clone(),
            ..other
        };
        assert_eq!(
            store.append(&context(), &reused).await,
            Err(Error::Invalid(
                "the append id cmd-1 was used before for other events".to_owned()
            ))
        );
    }
    assert_eq!(head(&store).await, 1);
}

async fn events_are_found_by_name_and_tags_and_read_with_their_tags_and_payload(store: Store) {
    let defined = NewEvent {
        payload: Payload::from_json(r#"{"capacity": 2, "title": "Rust"}"#).unwrap(),
        ..event("CourseDefined", &[("course", "c1")])
    };
    store
        .append(
            &context(),
            &plain(vec![
                defined.clone(),
                event("CourseDefined", &[("course", "c2")]),
                event("StudentSubscribed", &[("course", "c1"), ("student", "s1")]),
                event("StudentSubscribed", &[("course", "c2"), ("student", "s1")]),
            ]),
        )
        .await
        .unwrap();

    assert_eq!(positions(&store, &[named(&["CourseDefined"], &[])]).await, [0, 1]);
    assert_eq!(positions(&store, &[tagged(&[("course", "c1")])]).await, [0, 2]);
    assert_eq!(
        positions(&store, &[named(&["StudentSubscribed"], &[("student", "s1")])]).await,
        [2, 3]
    );
    assert_eq!(
        positions(
            &store,
            &[named(&["CourseDefined", "StudentSubscribed"], &[("course", "c2")])]
        )
        .await,
        [1, 3]
    );
    assert_eq!(
        positions(
            &store,
            &[
                named(&["CourseDefined"], &[("course", "c1")]),
                tagged(&[("course", "c2"), ("student", "s1")])
            ]
        )
        .await,
        [0, 3]
    );
    assert_eq!(positions(&store, &[named(&["Unknown"], &[])]).await, Vec::<u64>::new());

    let read = store
        .read(
            &context(),
            &[named(&["CourseDefined"], &[("course", "c1")])],
            Position::ZERO,
            None,
        )
        .await
        .unwrap();
    let stored = &read.events[0];
    assert_eq!((&stored.name, &stored.tags), (&defined.name, &defined.tags));
    // Engines may store JSON in another layout (PostgreSQL's jsonb does), so compare values.
    let json = |payload: &Payload| serde_json::from_str::<serde_json::Value>(payload.as_json()).unwrap();
    assert_eq!(json(&stored.payload), json(&defined.payload));
}

async fn conditions_hold_on_what_was_appended_since_their_marker(store: Store) {
    // 0: A with k=1. 1: B with k=2.
    store
        .append(
            &context(),
            &plain(vec![event("A", &[("k", "1")]), event("B", &[("k", "2")])]),
        )
        .await
        .unwrap();

    // Met, as k=1 was last appended at 0. This appends 2: C with k=3.
    store
        .append(
            &context(),
            &guarded(1, vec![tagged(&[("k", "1")])], vec![event("C", &[("k", "3")])]),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .append(&context(), &guarded(1, vec![tagged(&[("k", "2")])], vec![]))
            .await,
        Err(Error::ConditionFailed)
    );
    // By name: B was appended at 1.
    assert_eq!(
        store
            .append(&context(), &guarded(1, vec![named(&["B"], &[])], vec![]))
            .await,
        Err(Error::ConditionFailed)
    );
    // Met: there are B and k=3 since 1, but no B with k=3.
    store
        .append(
            &context(),
            &guarded(1, vec![named(&["B"], &[("k", "3")])], vec![event("D", &[])]),
        )
        .await
        .unwrap();
    // Met: tags of two events, but no one event carrying both.
    store
        .append(
            &context(),
            &guarded(0, vec![tagged(&[("k", "1"), ("k", "2")])], vec![event("E", &[])]),
        )
        .await
        .unwrap();
    // Either criterion failing fails the condition.
    let either = vec![tagged(&[("k", "9")]), tagged(&[("k", "3")])];
    assert_eq!(
        store.append(&context(), &guarded(2, either, vec![])).await,
        Err(Error::ConditionFailed)
    );
    // A condition selecting everything fails once anything was appended since its marker.
    assert_eq!(
        store.append(&context(), &guarded(4, vec![], vec![])).await,
        Err(Error::ConditionFailed)
    );
    store
        .append(
            &context(),
            &guarded(5, vec![Criterion::default()], vec![event("F", &[])]),
        )
        .await
        .unwrap();
    assert_eq!(head(&store).await, 6);
}

async fn events_matching_either_of_two_tag_pairs_are_read_page_by_page(store: Store) {
    let (first, second) = ([("a", "1"), ("b", "1")], [("c", "1"), ("d", "1")]);
    let events = (0..200)
        .map(|index| event("E", if index % 2 == 0 { &first } else { &second }))
        .collect();
    store.append(&context(), &plain(events)).await.unwrap();
    let criteria = [tagged(&first), tagged(&second)];

    let mut read = Vec::new();
    let mut from = Position::ZERO;
    loop {
        let page = store.read(&context(), &criteria, from, Some(32)).await.unwrap();
        let Some(last) = page.events.last() else { break };
        from = Position::new(last.position.value() + 1);
        read.extend(page.events.iter().map(|event| event.position.value()));
    }
    assert_eq!(read, (0..200).collect::<Vec<_>>());
}

async fn contexts_are_apart_and_a_new_one_is_empty(store: Store) {
    let billing = ContextName::new("billing").unwrap();
    let new = store.read(&billing, &[], Position::ZERO, None).await.unwrap();
    assert_eq!((new.head, new.events.len()), (Position::ZERO, 0));

    store
        .append(&context(), &plain(vec![event("A", &[("k", "1")])]))
        .await
        .unwrap();
    let appended = store
        .append(
            &billing,
            &guarded(0, vec![tagged(&[("k", "1")])], vec![event("A", &[("k", "1")])]),
        )
        .await
        .unwrap();

    assert_eq!(appended.first, Position::ZERO);
    assert_eq!(head(&store).await, 1);
    let tag = Tag::new("k", "1").unwrap();
    assert_eq!(
        store.read(&billing, &[], Position::ZERO, None).await.unwrap().events[0].tags,
        [tag]
    );
}

/// Returns an event named `A` with `payload`.
fn with_payload(payload: &str) -> NewEvent {
    NewEvent {
        payload: Payload::from_json(payload).unwrap(),
        ..event("A", &[])
    }
}

/// A payload is kept as its text: spacing, key order, number notation, and escapes, `\u0000`
/// included.
async fn payloads_are_read_back_as_written(store: Store) {
    let written = [r#"{"b": 1,  "a":1e2}"#, r#"{"s":"a\u0000b","n":-0,"x":1.50}"#, "[ ]"];
    store
        .append(
            &context(),
            &plain(written.iter().map(|payload| with_payload(payload)).collect()),
        )
        .await
        .unwrap();

    let read = store.read(&context(), &[], Position::ZERO, None).await.unwrap();
    let payloads: Vec<&str> = read.events.iter().map(|event| event.payload.as_json()).collect();
    assert_eq!(payloads, written);
}

/// A repeat compares payloads as text, so a payload written differently is another event.
async fn a_repeat_is_the_same_only_if_its_payloads_are_written_the_same(store: Store) {
    let under_id = |payload: &str| Append {
        id: Some(AppendId::new("cmd-1").unwrap()),
        ..plain(vec![with_payload(payload)])
    };
    let first = store.append(&context(), &under_id(r#"{"n":1e2,"a":1}"#)).await.unwrap();

    assert_eq!(
        store.append(&context(), &under_id(r#"{"n":1e2,"a":1}"#)).await,
        Ok(first)
    );
    for other in [r#"{"a":1,"n":1e2}"#, r#"{"n":100,"a":1}"#, r#"{"n": 1e2, "a": 1}"#] {
        assert_eq!(
            store.append(&context(), &under_id(other)).await,
            Err(Error::Invalid(
                "the append id cmd-1 was used before for other events".to_owned()
            )),
            "{other}"
        );
    }
}

/// A payload counts in bytes of its JSON, and `é` is two. One event over a limit refuses the whole
/// append, before its condition is looked at: running the command again would not help.
async fn an_event_at_the_limits_is_appended_and_one_over_them_refused(store: Store) {
    let store = store.with_limits(Limits {
        max_payload_bytes: 10,
        max_tags: 2,
    });
    let fitting = NewEvent {
        payload: Payload::from_json(r#"{"s":"é"}"#).unwrap(),
        ..event("A", &[("k", "1"), ("k", "2")])
    };
    assert_eq!(fitting.payload.as_json().len(), 10);
    store.append(&context(), &plain(vec![fitting.clone()])).await.unwrap();

    let long = with_payload(r#"{"s":"éa"}"#);
    let tagged = event("B", &[("k", "1"), ("k", "2"), ("k", "3")]);
    for (over, message) in [
        (long, "the event `A` has a payload of 11 bytes, over the limit of 10"),
        (tagged, "the event `B` has 3 tags, over the limit of 2"),
    ] {
        let refused = Err(Error::Invalid(message.to_owned()));
        let append = vec![fitting.clone(), over];
        assert_eq!(store.append(&context(), &plain(append.clone())).await, refused);
        assert_eq!(
            store.append(&context(), &guarded(0, Vec::new(), append)).await,
            refused,
            "under a condition that fails"
        );
    }
    assert_eq!(head(&store).await, 1);
}

async fn an_append_made_again_is_answered_whatever_the_limits_are_by_then(store: Store) {
    let once = Append {
        id: Some(AppendId::new("cmd-1").unwrap()),
        ..plain(vec![event("A", &[("k", "1"), ("k", "2")])])
    };
    let first = store.append(&context(), &once).await.unwrap();

    let lowered = store.with_limits(Limits {
        max_payload_bytes: 1,
        max_tags: 1,
    });

    assert_eq!(lowered.append(&context(), &once).await, Ok(first));
}
