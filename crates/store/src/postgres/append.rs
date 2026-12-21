//! Appends: decided under the context's head lock, and written in one statement.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::indexing_slicing
)]

use std::fmt::Write as _;

use lamport_core::{
    Actor, Append, AppendId, Appended, CommandId, Condition, ContextName, CorrelationId, Criterion, Decision, Earlier,
    Error, Limits, Metadata, NewEvent, PersonalTag, Position, Result, Tag, TraceParent, decide,
};
use laravel::db::Transaction;
use laravel::time::ZonedDateTime;

use super::listen::Channel;
use super::personal::{self, COLUMNS, fetch_apart, reference, same_personal, write_apart};
use super::read::{check_personal_tags, matches, named, personal_of};
use super::statement::{Statement, bigint, connection, storage};
use super::tables::ContextTables;

/// A stored event as an earlier append left it: its name, its tags as stored, its payload, and
/// its personal data as a read returns it.
type StoredRow = (String, String, String, Option<String>);

/// Returns, for each event of `append`, a new reference if it has personal data.
fn references(append: &Append) -> Vec<Option<String>> {
    append.events.iter().map(|event| reference(&event.personal)).collect()
}

/// Appends to a context, in one transaction on its connection.
///
/// The transaction locks the head row, so appends to a context take turns: positions are
/// gap-free and become visible in order. Under the lock it reads the receipt of an earlier
/// append by the same actor under the same identifier, checks the condition, asks `decide`, and
/// writes what it is told in one statement. With `notify`, that statement also notifies the
/// events channel with the context's name, which PostgreSQL delivers once the append commits.
///
/// Personal data kept on another connection is written and committed there first, so an event
/// never refers to data that is missing; an append that fails after leaves data no event refers
/// to, for pruning.
///
/// # Errors
///
/// Returns the errors of `decide`, and [`Error::Storage`] if the database fails.
pub(crate) async fn append(
    tables: &ContextTables,
    append: &Append,
    limits: Limits,
    notify: Option<&ContextName>,
) -> Result<Appended> {
    let tags = append.events.iter().flat_map(|event| &event.personal_tags);
    let criteria = append.condition.iter().flat_map(|condition| named(&condition.criteria));
    check_personal_tags(tables, tags.map(|personal| &personal.tag).chain(criteria))?;
    let references = references(append);
    let data = append
        .events
        .iter()
        .zip(&references)
        .filter_map(|(event, reference)| Some((reference.as_ref()?, event.personal.as_slice())));
    write_apart(tables, data, laravel::now()).await?;
    #[cfg(feature = "failure_injection")]
    fail::fail_point!(lamport_core::failpoints::AFTER_PERSONAL_WRITE, |_| {
        Err(Error::Storage(
            "a failure was injected after the personal data was written".to_owned(),
        ))
    });
    connection(tables)?
        .transaction(async |tx| Ok(decided(tx, tables, append, &references, limits, notify).await?))
        .await
        .map_err(|error| error.downcast_ref::<Error>().cloned().unwrap_or_else(|| storage(error)))
}

/// Decides and writes an append inside `tx`.
///
/// # Errors
///
/// Returns the errors of `decide`, and [`Error::Storage`] if the database fails.
pub(super) async fn decided(
    tx: &mut Transaction<'_>,
    tables: &ContextTables,
    append: &Append,
    references: &[Option<String>],
    limits: Limits,
    notify: Option<&ContextName>,
) -> Result<Appended> {
    let head = lock_head(tx, tables, HeadLock::Append).await?;
    let earlier = match &append.id {
        Some(id) => earlier(tx, tables, append, id).await?,
        None => None,
    };
    // `decide` answers a repeat and refuses a marker past the head before it looks at the
    // condition, and the head alone answers criteria that select everything.
    let violated = match &append.condition {
        Some(condition)
            if earlier.is_none() && condition.marker <= head && !Criterion::select_everything(&condition.criteria) =>
        {
            violated(tables, condition)
                .within(tx)
                .scalar::<bool>()
                .await
                .map_err(storage)?
                .unwrap_or(false)
        }
        _ => false,
    };
    match decide(head, earlier, violated, append, limits)? {
        Decision::Repeat(appended) => Ok(appended),
        Decision::Accept(appended) => {
            write(tables, append, references, appended, &laravel::now(), notify)?
                .within(tx)
                .statement()
                .await
                .map_err(storage)?;
            Ok(appended)
        }
    }
}

/// How a transaction locks a context's head row, which decides whom it takes turns with.
///
/// Whatever else a transaction locks, the head comes first, so two never wait for each other: an
/// erase then locks the subject's personal data and the snapshots, as a durable attempt that
/// appended and keeps a snapshot does.
#[derive(Debug, Clone, Copy)]
pub(super) enum HeadLock {
    /// An append's, which takes turns with other appends and with erases.
    Append,
    /// An erase's, which takes turns with everyone.
    Erase,
    /// That of writing a snapshot, which takes turns with erases only.
    Snapshot,
}

/// Locks the context's head row and returns the position the next event gets.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if the row is
/// missing or negative.
pub(super) async fn lock_head(tx: &mut Transaction<'_>, tables: &ContextTables, lock: HeadLock) -> Result<Position> {
    // ponytail: the head row stays locked until the append commits, so one context takes about
    // one append per commit's flush, near 800 a second however many writers it has (measured
    // in Phase 7). Group commit, one transaction for the appends waiting on the lock, if a
    // context needs more.
    let head = &tables.head;
    let strength = match lock {
        HeadLock::Append => "NO KEY UPDATE",
        HeadLock::Erase => "UPDATE",
        HeadLock::Snapshot => "KEY SHARE",
    };
    let next = Statement {
        sql: format!(r#"SELECT next_position FROM "{head}" FOR {strength}"#),
        binds: Vec::new(),
    }
    .within(tx)
    .scalar::<i64>()
    .await
    .map_err(storage)?
    .ok_or_else(|| Error::Internal(format!("the head table `{head}` has no row")))?;
    position(next)
}

/// Returns the positions the append of `actor` under `id` got, while its receipt is kept.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
pub(crate) async fn receipt(tables: &ContextTables, actor: Option<&Actor>, id: &AppendId) -> Result<Option<Appended>> {
    receipt_statement(tables, actor, id)
        .on(&connection(tables)?)
        .select_one_as::<(i64, i64)>()
        .await
        .map_err(storage)?
        .map(|(first, next)| appended(first, next))
        .transpose()
}

/// Builds the read of `actor`'s receipt under `id`: its first and next positions.
fn receipt_statement(tables: &ContextTables, actor: Option<&Actor>, id: &AppendId) -> Statement {
    let mut receipt = Statement::default();
    let actor = receipt.is("actor", actor.map(Actor::as_str));
    let placeholder = receipt.text(id.as_str());
    receipt.sql = format!(
        r#"SELECT first_position, next_position FROM "{}" WHERE {actor} AND append_id = {placeholder}"#,
        tables.append_receipts
    );
    receipt
}

/// Returns the positions a receipt holds.
///
/// # Errors
///
/// Returns [`Error::Internal`] if a position is negative.
fn appended(first: i64, next: i64) -> Result<Appended> {
    Ok(Appended {
        first: position(first)?,
        next: position(next)?,
    })
}

/// Returns the earlier append by the actor of `append` under `id`, if there was one, and whether
/// it stored the same events.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails.
async fn earlier(
    tx: &mut Transaction<'_>,
    tables: &ContextTables,
    append: &Append,
    id: &AppendId,
) -> Result<Option<Earlier>> {
    let Some((first, next)) = receipt_statement(tables, append.metadata.actor.as_ref(), id)
        .within(tx)
        .select_one_as::<(i64, i64)>()
        .await
        .map_err(storage)?
    else {
        return Ok(None);
    };
    let mut stored = Statement::default();
    let (from, before) = (stored.integer(first), stored.integer(next));
    stored.sql = format!(
        r#"SELECT e.name, e.tags::text, e.payload::text, {} FROM "{}" e WHERE e.position >= {from} AND e.position < {before} ORDER BY e.position"#,
        personal_of(tables, "e"),
        tables.events
    );
    let mut rows = stored.within(tx).select_as::<StoredRow>().await.map_err(storage)?;
    fetch_apart(tables, rows.iter_mut().map(|row| &mut row.3)).await?;
    Ok(Some(Earlier {
        appended: appended(first, next)?,
        same_events: same_events(&rows, &append.events)?,
    }))
}

/// Returns the statement that tells whether `condition`'s criteria select an event at or after
/// its marker. The criteria must not select everything: the head answers that.
fn violated(tables: &ContextTables, condition: &Condition) -> Statement {
    let mut statement = Statement::default();
    let from = statement.integer(bigint(condition.marker.value()));
    let exists: Vec<String> = condition
        .criteria
        .iter()
        .map(|criterion| format!("EXISTS {}", matches(&mut statement, tables, criterion, &from, None)))
        .collect();
    statement.sql = format!("SELECT {}", exists.join(" OR "));
    statement
}

/// Returns the statement that writes an accepted append.
///
/// The head moves to `appended.next`, the events and their tags are inserted from
/// `appended.first` on, and so is the receipt. Each event keeps its reference among `references`, and its personal data is inserted under it,
/// unless that data is on another connection, where it was written first.
///
/// With `notify`, it notifies the events channel with that context's name.
///
/// # Errors
///
/// Returns [`Error::Internal`] if a position does not fit a `bigint`.
// ponytail: one statement holds at most 65,535 bound values, about 6,000 events of two tags;
// split larger appends into several statements in the same transaction.
fn write(
    tables: &ContextTables,
    append: &Append,
    references: &[Option<String>],
    appended: Appended,
    now: &ZonedDateTime,
    notify: Option<&ContextName>,
) -> Result<Statement> {
    let mut statement = Statement::default();
    let next = statement.integer(bigint_of(appended.next)?);
    let mut sql = format!(r#"WITH h AS (UPDATE "{}" SET next_position = {next})"#, tables.head);
    let mut at: Option<String> = None;
    let mut metadata: Option<String> = None;

    let mut events = Vec::with_capacity(append.events.len());
    let mut positions = Vec::with_capacity(append.events.len());
    let mut personal = Vec::new();
    let inline = tables.personal_apart().is_none();
    for ((offset, event), reference) in append.events.iter().enumerate().zip(references) {
        let offset = u64::try_from(offset).map_err(|error| Error::Internal(format!("too many events: {error}")))?;
        let at_position = appended
            .first
            .value()
            .checked_add(offset)
            .ok_or_else(|| Error::Internal("an event's position is past u64::MAX".to_owned()))?;
        let position = statement.integer(bigint_of(Position::new(at_position))?);
        let name = statement.text(event.name.as_str());
        let payload = statement.text(event.payload.as_json());
        let tags = statement.text(tags_json(&event.tags)?);
        let at = at.get_or_insert_with(|| statement.timestamp(now.clone()));
        let metadata = metadata.get_or_insert_with(|| bind_metadata(&mut statement, &append.metadata));
        let reference = match reference {
            None => "NULL".to_owned(),
            Some(reference) => {
                let reference = format!("{}::uuid", statement.text(reference.as_str()));
                if inline {
                    for entry in &event.personal {
                        personal.push(personal::row(&mut statement, &reference, entry, at));
                    }
                }
                reference
            }
        };
        events.push(format!(
            "({position}, {name}, {payload}::json, {tags}::jsonb, {metadata}, {at}, {reference})"
        ));
        positions.push(position);
    }
    if !events.is_empty() {
        let _ = write!(
            sql,
            r#", e AS (INSERT INTO "{}" (position, name, payload, tags, actor, correlation, causation, causation_id, trace, recorded_at, reference) VALUES {})"#,
            tables.events,
            events.join(", ")
        );
    }
    if !personal.is_empty() {
        let _ = write!(
            sql,
            r#", p AS (INSERT INTO "{}" {COLUMNS} VALUES {})"#,
            tables.personal,
            personal.join(", ")
        );
    }

    let mut tags = Vec::new();
    for (event, position) in append.events.iter().zip(&positions) {
        for tag in &event.tags {
            let (key, value) = (statement.text(tag.key.as_str()), statement.text(tag.value.as_str()));
            tags.push(format!("({key}, {value}, {position})"));
        }
    }
    if !tags.is_empty() {
        // An event may carry a tag twice; its row is stored once.
        let _ = write!(
            sql,
            r#", t AS (INSERT INTO "{}" (key, value, position) VALUES {} ON CONFLICT DO NOTHING)"#,
            tables.tags,
            tags.join(", ")
        );
    }

    sql.push_str(&personal_tags(&mut statement, tables, append, &positions));

    if let Some(id) = &append.id {
        let actor = statement.optional_text(append.metadata.actor.as_ref().map(Actor::as_str));
        let id = statement.text(id.as_str());
        let first = statement.integer(bigint_of(appended.first)?);
        let at = at.get_or_insert_with(|| statement.timestamp(now.clone()));
        let _ = write!(
            sql,
            r#", r AS (INSERT INTO "{}" (actor, append_id, first_position, next_position, written_at) VALUES ({actor}, {id}, {first}, {next}, {at}))"#,
            tables.append_receipts
        );
    }
    // ponytail: PostgreSQL commits notifying transactions one at a time, under one lock for the
    // whole server, so appends to many contexts at once lose about a fifth of their throughput
    // (16 writers on 16 contexts: 5,400 a second without, 4,350 with). Within one context, appends
    // already take turns on its head, and lose 2 to 5 percent. `LAMPORT_NOTIFY=false` gives the
    // throughput back, and workers then poll.
    match notify {
        Some(context) => {
            let context = statement.text(context.as_str());
            let _ = write!(sql, " SELECT pg_notify('{}', {context})", Channel::Events.name());
        }
        None => sql.push_str(" SELECT 1"),
    }
    statement.sql = sql;
    Ok(statement)
}

/// Returns the part of the append's statement that inserts its events' personal tags, each under
/// its event's placeholder in `positions`, or nothing without any.
fn personal_tags(statement: &mut Statement, tables: &ContextTables, append: &Append, positions: &[String]) -> String {
    let mut rows = Vec::new();
    for (event, position) in append.events.iter().zip(positions) {
        for PersonalTag { tag, subject } in &event.personal_tags {
            let [key, value, subject_key, subject_value] = [
                tag.key.as_str(),
                tag.value.as_str(),
                subject.key.as_str(),
                subject.value.as_str(),
            ]
            .map(|text| statement.text(text));
            rows.push(format!("({key}, {value}, {position}, {subject_key}, {subject_value})"));
        }
    }
    if rows.is_empty() {
        return String::new();
    }
    // An event may carry a tag twice; its row is stored once.
    format!(
        r#", pt AS (INSERT INTO "{}" (key, value, position, subject_key, subject_value) VALUES {} ON CONFLICT DO NOTHING)"#,
        tables.personal_tags,
        rows.join(", ")
    )
}

/// Binds `metadata` and returns its placeholders, in the order of the events table's columns.
fn bind_metadata(statement: &mut Statement, metadata: &Metadata) -> String {
    let Metadata {
        actor,
        correlation,
        causation,
        trace,
    } = metadata;
    [
        statement.optional_text(actor.as_ref().map(Actor::as_str)),
        statement.optional_text(correlation.as_ref().map(CorrelationId::as_str)),
        statement.optional_text(causation.as_ref().map(|causation| causation.command.as_str())),
        statement.optional_integer(
            causation
                .as_ref()
                .and_then(|causation| causation.id)
                .map(CommandId::value),
        ),
        statement.optional_text(trace.as_ref().map(TraceParent::as_str)),
    ]
    .join(", ")
}

/// Returns tags as they are stored: a JSON array of `[key, value]` pairs, in order.
///
/// # Errors
///
/// Returns [`Error::Internal`] if they do not serialize, which strings always do.
fn tags_json(tags: &[Tag]) -> Result<String> {
    let pairs: Vec<[&str; 2]> = tags.iter().map(|tag| [tag.key.as_str(), tag.value.as_str()]).collect();
    serde_json::to_string(&pairs).map_err(|error| Error::Internal(format!("tags do not serialize: {error}")))
}

/// Returns whether the events an earlier append stored are `events`.
///
/// They are if they have the same names, tags in the same order, payloads written the same, as
/// `json` keeps their text, and the same personal data, of which an erased subject's matches
/// whatever the event holds.
///
/// # Errors
///
/// Returns [`Error::Internal`] if stored personal data does not decode.
fn same_events(stored: &[StoredRow], events: &[NewEvent]) -> Result<bool> {
    if stored.len() != events.len() {
        return Ok(false);
    }
    for ((name, tags, payload, personal), event) in stored.iter().zip(events) {
        let tags_match = serde_json::from_str::<Vec<(String, String)>>(tags).is_ok_and(|tags| {
            tags.len() == event.tags.len()
                && tags
                    .iter()
                    .zip(&event.tags)
                    .all(|((key, value), tag)| key == tag.key.as_str() && value == tag.value.as_str())
        });
        let personal_match = same_personal(personal.as_deref(), &event.personal)?;
        if !(name == event.name.as_str() && tags_match && payload == event.payload.as_json() && personal_match) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Returns a stored position as a [`Position`].
///
/// # Errors
///
/// Returns [`Error::Internal`] if it is negative, which the tables never hold.
fn position(value: i64) -> Result<Position> {
    u64::try_from(value)
        .map(Position::new)
        .map_err(|error| Error::Internal(format!("a stored position is negative: {error}")))
}

/// Returns `position` as a `bigint`.
///
/// # Errors
///
/// Returns [`Error::Internal`] if it does not fit, which `decide` keeps from happening.
fn bigint_of(position: Position) -> Result<i64> {
    i64::try_from(position.value())
        .map_err(|error| Error::Internal(format!("position {position} is past i64::MAX: {error}")))
}

#[cfg(test)]
mod tests {
    use lamport_core::{
        Actor, Append, AppendId, Appended, Causation, CommandId, CommandName, Condition, ContextName, CorrelationId,
        Criterion, Metadata, NewEvent, Payload, Position, Tag, TraceParent,
    };
    use laravel::time::ZonedDateTime;

    use super::{references, same_events, violated, write};
    use crate::postgres::statement::Bind;
    use crate::postgres::tables::ContextTables;

    fn tables() -> ContextTables {
        ContextTables::new(&ContextName::new("billing").unwrap()).unwrap()
    }

    fn event(name: &str, tags: &[(&str, &str)], payload: &str) -> NewEvent {
        NewEvent {
            name: lamport_core::EventName::new(name).unwrap(),
            tags: tags
                .iter()
                .map(|(key, value)| Tag::new(*key, *value).unwrap())
                .collect(),
            payload: Payload::from_json(payload).unwrap(),
            personal: Vec::new(),
            personal_tags: Vec::new(),
        }
    }

    fn text(value: &str) -> Bind {
        Bind::Text(value.to_owned())
    }

    const TRACE: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    fn now() -> ZonedDateTime {
        "2026-12-12T10:00:00+00:00[UTC]".parse().unwrap()
    }

    #[test]
    fn an_accepted_append_moves_the_head_and_inserts_events_tags_and_receipt_in_one_statement() {
        let append = Append {
            events: vec![
                event("A", &[("course", "c1"), ("student", "s1")], r#"{"x":1}"#),
                event("B", &[], "{}"),
            ],
            metadata: Metadata {
                actor: Some(Actor::new("7").unwrap()),
                correlation: Some(CorrelationId::new("req-1").unwrap()),
                causation: Some(Causation {
                    command: CommandName::new("Subscribe").unwrap(),
                    id: Some(CommandId::new(3)),
                }),
                trace: Some(TraceParent::new(TRACE).unwrap()),
            },
            id: Some(AppendId::new("cmd-1").unwrap()),
            ..Append::default()
        };
        let appended = Appended {
            first: Position::new(4),
            next: Position::new(6),
        };

        let statement = write(&tables(), &append, &references(&append), appended, &now(), None).unwrap();

        assert_eq!(
            statement.sql,
            "WITH h AS (UPDATE \"billing_head\" SET next_position = $1::bigint), \
             e AS (INSERT INTO \"billing_events\" (position, name, payload, tags, actor, correlation, causation, causation_id, trace, recorded_at, reference) VALUES \
             ($2::bigint, $3::text, $4::text::json, $5::text::jsonb, $7::text, $8::text, $9::text, $10::bigint, $11::text, $6::timestamptz, NULL), \
             ($12::bigint, $13::text, $14::text::json, $15::text::jsonb, $7::text, $8::text, $9::text, $10::bigint, $11::text, $6::timestamptz, NULL)), \
             t AS (INSERT INTO \"billing_tags\" (key, value, position) VALUES \
             ($16::text, $17::text, $2::bigint), ($18::text, $19::text, $2::bigint) ON CONFLICT DO NOTHING), \
             r AS (INSERT INTO \"billing_append_receipts\" (actor, append_id, first_position, next_position, written_at) VALUES \
             ($20::text, $21::text, $22::bigint, $1::bigint, $6::timestamptz)) \
             SELECT 1"
        );
        assert_eq!(
            statement.binds,
            [
                Bind::Integer(6),
                Bind::Integer(4),
                text("A"),
                text(r#"{"x":1}"#),
                text(r#"[["course","c1"],["student","s1"]]"#),
                Bind::Timestamp(now()),
                text("7"),
                text("req-1"),
                text("Subscribe"),
                Bind::Integer(3),
                text(TRACE),
                Bind::Integer(5),
                text("B"),
                text("{}"),
                text("[]"),
                text("course"),
                text("c1"),
                text("student"),
                text("s1"),
                text("7"),
                text("cmd-1"),
                Bind::Integer(4),
            ]
        );
    }

    #[test]
    fn an_append_without_tags_or_id_writes_only_the_head_and_events() {
        let append = Append {
            events: vec![event("B", &[], "{}")],
            ..Append::default()
        };
        let appended = Appended {
            first: Position::new(0),
            next: Position::new(1),
        };

        let statement = write(&tables(), &append, &references(&append), appended, &now(), None).unwrap();

        assert_eq!(
            statement.sql,
            "WITH h AS (UPDATE \"billing_head\" SET next_position = $1::bigint), \
             e AS (INSERT INTO \"billing_events\" (position, name, payload, tags, actor, correlation, causation, causation_id, trace, recorded_at, reference) VALUES \
             ($2::bigint, $3::text, $4::text::json, $5::text::jsonb, NULL::text, NULL::text, NULL::text, NULL::bigint, NULL::text, $6::timestamptz, NULL)) \
             SELECT 1"
        );
    }

    #[test]
    fn a_condition_is_violated_if_any_criterion_selects_an_event_from_its_marker_on() {
        let condition = Condition {
            marker: Position::new(9),
            criteria: vec![
                Criterion {
                    names: Vec::new(),
                    tags: vec![Tag::new("course", "c1").unwrap()],
                },
                Criterion {
                    names: vec![lamport_core::EventName::new("A").unwrap()],
                    tags: Vec::new(),
                },
            ],
        };

        let statement = violated(&tables(), &condition);

        assert_eq!(
            statement.sql,
            "SELECT EXISTS (SELECT t.position FROM \"billing_tags\" t WHERE t.key = $2::text AND t.value = $3::text AND t.position >= $1::bigint) \
             OR EXISTS (SELECT n.position FROM \"billing_events\" n WHERE n.name IN ($4::text) AND n.position >= $1::bigint)"
        );
        assert_eq!(
            statement.binds,
            [Bind::Integer(9), text("course"), text("c1"), text("A")]
        );
    }

    #[test]
    fn stored_events_are_the_same_if_names_tags_and_payload_text_match() {
        let events = [
            event("A", &[("course", "c1")], r#"{"b":1,"a":2}"#),
            event("B", &[], "{}"),
        ];
        // `json` keeps a payload's text; `jsonb` keeps tags with its own spacing.
        let stored = |payload: &str, tags: &str| {
            vec![
                ("A".to_owned(), tags.to_owned(), payload.to_owned(), None),
                ("B".to_owned(), "[]".to_owned(), "{}".to_owned(), None),
            ]
        };

        assert_eq!(
            same_events(&stored(r#"{"b":1,"a":2}"#, r#"[["course", "c1"]]"#), &events),
            Ok(true)
        );
        assert_eq!(
            same_events(&stored(r#"{"a": 2, "b": 1}"#, r#"[["course", "c1"]]"#), &events),
            Ok(false)
        );
        assert_eq!(
            same_events(&stored(r#"{"b":1,"a":2}"#, r#"[["course", "c2"]]"#), &events),
            Ok(false)
        );
        assert_eq!(
            same_events(
                &stored(r#"{"b":1,"a":2}"#, r#"[["course", "c1"]]"#)
                    .into_iter()
                    .take(1)
                    .collect::<Vec<_>>(),
                &events
            ),
            Ok(false)
        );
    }

    #[test]
    fn stored_events_are_the_same_if_their_personal_data_matches_or_was_erased() {
        let events = [NewEvent {
            personal: vec![lamport_core::PersonalEntry {
                subject: Tag::new("student", "ada").unwrap(),
                fields: Payload::from_json(r#"{"email":"ada@example.com"}"#).unwrap(),
            }],
            ..event("Registered", &[("student", "ada")], "{}")
        }];
        let stored = |personal: Option<&str>| {
            vec![(
                "Registered".to_owned(),
                r#"[["student", "ada"]]"#.to_owned(),
                "{}".to_owned(),
                personal.map(str::to_owned),
            )]
        };

        let same = |personal| same_events(&stored(personal), &events);
        assert_eq!(
            same(Some(r#"[["student", "ada", {"email":"ada@example.com"}]]"#)),
            Ok(true)
        );
        assert_eq!(same(Some(r#"[["student", "ada", null]]"#)), Ok(true), "erased");
        assert_eq!(
            same(Some(r#"[["student", "ada", {"email":"ada@example.org"}]]"#)),
            Ok(false)
        );
        assert_eq!(
            same(Some(r#"[["student", "bob", {"email":"ada@example.com"}]]"#)),
            Ok(false)
        );
        assert_eq!(same(None), Ok(false));
    }
}
