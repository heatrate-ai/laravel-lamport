//! Reads: the events criteria select, with the head, in one statement.

use std::fmt::Write as _;
use std::time::SystemTime;

use lamport_core::{
    Actor, Causation, CommandId, CommandName, CorrelationId, Criterion, Error, EventName, Metadata, Payload,
    PersonalEntry, Position, Result, Selection, StoredEvent, Tag, TagKey, TraceParent, merge,
};
use laravel::db::FromRow;
use laravel::time::Timestamp;
use serde_json::value::RawValue;

use super::personal::fetch_apart;
use super::statement::{Statement, bigint, connection, storage};
use super::tables::ContextTables;

/// A row of a read: the head, then the event's columns, all `None` when the read selects no event.
#[derive(Debug, Clone, Default, FromRow)]
pub(super) struct Row {
    pub(super) head: i64,
    pub(super) position: Option<i64>,
    pub(super) name: Option<String>,
    pub(super) payload: Option<String>,
    pub(super) tags: Option<String>,
    pub(super) actor: Option<String>,
    pub(super) correlation: Option<String>,
    pub(super) causation: Option<String>,
    pub(super) causation_id: Option<i64>,
    pub(super) trace: Option<String>,
    pub(super) recorded_at: Option<Timestamp>,
    pub(super) personal: Option<String>,
}

/// One subject's personal data of an event, as [`personal_of`] returns it: the subject's tag, and
/// the fields as JSON, or `None` once the subject was erased.
pub(super) struct PersonalRow {
    pub(super) key: String,
    pub(super) value: String,
    pub(super) fields: Option<Box<RawValue>>,
}

impl PersonalRow {
    /// Returns the rows `json` holds, a JSON array of `[key, value, fields]`; `None` holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Internal`] if `json` does not decode, without quoting it.
    pub(super) fn parse(json: Option<&str>) -> Result<Vec<Self>> {
        let Some(json) = json else { return Ok(Vec::new()) };
        let rows: Vec<(String, String, Option<Box<RawValue>>)> = serde_json::from_str(json).map_err(|error| {
            Error::Internal(format!(
                "stored personal data does not decode: {}",
                error.classify() as u8
            ))
        })?;
        Ok(rows
            .into_iter()
            .map(|(key, value, fields)| Self { key, value, fields })
            .collect())
    }
}

/// Returns the SQL expression of the personal data of the event aliased `event`, as `personal`:
/// a JSON array of `[key, value, fields]`, one per subject, or `NULL` for an event without any.
///
/// Personal data on another connection can't be joined: the expression is then the event's
/// reference, which [`fetch_apart`] replaces with the data.
pub(super) fn personal_of(tables: &ContextTables, event: &str) -> String {
    if tables.personal_apart().is_some() {
        return format!("{event}.reference::text AS personal");
    }
    // ponytail: one index lookup per event with personal data, about 1 µs each: reading 10,000
    // such events takes 14.8 ms of SQL against 5.3 ms without (measured in Phase 17). Join the selected
    // events' references in one hash join if reads that long ever matter more than snapshots.
    format!(
        r#"CASE WHEN {event}.reference IS NULL THEN NULL ELSE (SELECT json_agg(json_build_array(p.subject_key, p.subject_value, p.fields))::text FROM "{}" p WHERE p.reference = {event}.reference) END AS personal"#,
        tables.personal
    )
}

/// Reads the events of a context that `criteria` select, from `from` on, at most `limit`.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if a stored row
/// does not decode.
pub(crate) async fn read(
    tables: &ContextTables,
    criteria: &[Criterion],
    from: Position,
    limit: Option<usize>,
) -> Result<Selection> {
    check_personal_tags(tables, named(criteria))?;
    let mut rows = statement(tables, criteria, from, limit)
        .on(&connection(tables)?)
        .select_as::<Row>()
        .await
        .map_err(storage)?;
    fetch_apart(tables, rows.iter_mut().map(|row| &mut row.personal)).await?;
    selection(rows)
}

/// Builds the read.
///
/// The head row is joined to the events, so both come from one snapshot. When the criteria
/// select something less than everything, the positions they select are found first, each
/// criterion from an index that holds its matches in position order, and kept apart
/// (`MATERIALIZED`), so that the events are looked up by the few positions found and never
/// walked in search of them.
fn statement(tables: &ContextTables, criteria: &[Criterion], from: Position, limit: Option<usize>) -> Statement {
    let mut read = Statement::default();
    let from = read.integer(bigint(from.value()));
    let limit = limit.map(|limit| read.integer(bigint(u64::try_from(limit).unwrap_or(u64::MAX))));
    let inner = selected(&mut read, tables, criteria, &from, limit.as_deref());
    read.sql = select(tables, &inner);
    read
}

/// Returns the subquery of the events `criteria` select from `from` on, at most `limit`, in
/// position order; `from` and `limit` are placeholders or expressions.
pub(super) fn selected(
    read: &mut Statement,
    tables: &ContextTables,
    criteria: &[Criterion],
    from: &str,
    limit: Option<&str>,
) -> String {
    let events = &tables.events;
    if Criterion::select_everything(criteria) {
        let limited = match &limit {
            Some(limit) => format!(" ORDER BY position LIMIT {limit}"),
            None => " ORDER BY position".to_owned(),
        };
        format!(r#"SELECT * FROM "{events}" WHERE position >= {from}{limited}"#)
    } else {
        let matches: Vec<String> = criteria
            .iter()
            .map(|criterion| matches(read, tables, criterion, from, limit))
            .collect();
        let ordered = match &limit {
            Some(limit) => format!(" ORDER BY u.position LIMIT {limit}"),
            None => " ORDER BY u.position".to_owned(),
        };
        format!(
            r#"WITH matches AS MATERIALIZED (SELECT u.position FROM ({}) u{ordered}) SELECT v.* FROM matches m JOIN "{events}" v ON v.position = m.position"#,
            matches.join(" UNION ")
        )
    }
}

/// Returns the read of the events `inner` selects, joined to the head row, so both come from one
/// snapshot.
fn select(tables: &ContextTables, inner: &str) -> String {
    format!(
        r#"SELECT h.next_position AS head, e.position, e.name, e.payload::text, e.tags::text, e.actor, e.correlation, e.causation, e.causation_id, e.trace, e.recorded_at, {} FROM "{}" h LEFT JOIN LATERAL ({inner}) e ON true ORDER BY e.position"#,
        personal_of(tables, "e"),
        tables.head
    )
}

/// Reads the events of a context at `positions`, in position order.
///
/// # Errors
///
/// Returns [`Error::Storage`] if the database fails, and [`Error::Internal`] if a stored row
/// does not decode.
pub(crate) async fn at(tables: &ContextTables, positions: &[Position]) -> Result<Vec<StoredEvent>> {
    if positions.is_empty() {
        return Ok(Vec::new());
    }
    let mut read = Statement::default();
    let list: Vec<String> = positions.iter().map(ToString::to_string).collect();
    let list = read.text(list.join(","));
    read.sql = select(
        tables,
        &format!(
            r#"SELECT * FROM "{}" WHERE position = ANY(string_to_array({list}, ',')::bigint[])"#,
            tables.events
        ),
    );
    let mut rows = read
        .on(&connection(tables)?)
        .select_as::<Row>()
        .await
        .map_err(storage)?;
    fetch_apart(tables, rows.iter_mut().map(|row| &mut row.personal)).await?;
    Ok(selection(rows)?.events)
}

/// Returns every tag `criteria` name.
pub(super) fn named(criteria: &[Criterion]) -> impl Iterator<Item = &Tag> {
    criteria.iter().flat_map(|criterion| &criterion.tags)
}

/// Checks that no personal tag is among `tags` in a context that keeps its personal data on
/// another connection, where an append could not write it, or check it, in its transaction.
///
/// # Errors
///
/// Returns [`Error::Invalid`] naming the first personal tag by its key.
pub(super) fn check_personal_tags<'a>(tables: &ContextTables, mut tags: impl Iterator<Item = &'a Tag>) -> Result<()> {
    if tables.personal_apart().is_none() {
        return Ok(());
    }
    match tags.find(|tag| tag.is_personal()) {
        None => Ok(()),
        Some(tag) => Err(Error::Invalid(format!(
            "the personal tag `{}` needs the context's personal data on the context's own connection, so an \
             append can check it: remove the context's PERSONAL_CONNECTION, or use another context",
            tag.key
        ))),
    }
}

/// Returns a parenthesized subquery of the positions from `from` on that `criterion` selects,
/// in position order and at most `limit` of them; `from` and `limit` are placeholders.
///
/// It starts from an index that holds the matches in position order: the tags of the
/// criterion's first tag, or the events of its names. A personal tag is looked up in the table
/// of personal tags, which no other criterion reads; it holds a row per subject, hence the
/// `DISTINCT`. The criterion must ask for something.
pub(super) fn matches(
    statement: &mut Statement,
    tables: &ContextTables,
    criterion: &Criterion,
    from: &str,
    limit: Option<&str>,
) -> String {
    let events = &tables.events;
    let table = |tag: &Tag| {
        if tag.is_personal() {
            &tables.personal_tags
        } else {
            &tables.tags
        }
    };
    let (mut sql, alias) = if let Some((first, others)) = criterion.tags.split_first() {
        let (key, value) = (statement.text(first.key.as_str()), statement.text(first.value.as_str()));
        let distinct = if first.is_personal() { "DISTINCT " } else { "" };
        let mut sql = format!(
            r#"(SELECT {distinct}t.position FROM "{}" t WHERE t.key = {key} AND t.value = {value} AND t.position >= {from}"#,
            table(first)
        );
        for tag in others {
            let (key, value) = (statement.text(tag.key.as_str()), statement.text(tag.value.as_str()));
            let _ = write!(
                sql,
                r#" AND EXISTS (SELECT 1 FROM "{}" o WHERE o.position = t.position AND o.key = {key} AND o.value = {value})"#,
                table(tag)
            );
        }
        if !criterion.names.is_empty() {
            let names = names(statement, &criterion.names);
            let _ = write!(
                sql,
                r#" AND EXISTS (SELECT 1 FROM "{events}" n WHERE n.position = t.position AND n.name IN ({names}))"#
            );
        }
        (sql, "t")
    } else {
        let names = names(statement, &criterion.names);
        (
            format!(r#"(SELECT n.position FROM "{events}" n WHERE n.name IN ({names}) AND n.position >= {from}"#),
            "n",
        )
    };
    if let Some(limit) = limit {
        let _ = write!(sql, " ORDER BY {alias}.position LIMIT {limit}");
    }
    sql.push(')');
    sql
}

/// Binds each of `names` and returns their placeholders, separated by commas.
fn names(read: &mut Statement, names: &[EventName]) -> String {
    names
        .iter()
        .map(|name| read.text(name.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Decodes the rows of a read.
///
/// # Errors
///
/// Returns [`Error::Internal`] if there is no row, as the head table always has one, or if a
/// row does not decode.
pub(super) fn selection(rows: Vec<Row>) -> Result<Selection> {
    let Some(&Row { head, .. }) = rows.first() else {
        return Err(Error::Internal("the context's head table has no row".to_owned()));
    };
    let events = rows.into_iter().filter_map(|row| stored(row).transpose());
    Ok(Selection {
        events: events.collect::<Result<_>>()?,
        head: Position::new(
            u64::try_from(head).map_err(|error| Error::Internal(format!("the head is negative: {error}")))?,
        ),
    })
}

/// Decodes the event of `row`, or returns `None` if it has none. Tags are stored as a JSON array
/// of `[key, value]` pairs, in order.
///
/// # Errors
///
/// Returns [`Error::Internal`] if a column does not decode; the message never quotes the
/// payload.
fn stored(row: Row) -> Result<Option<StoredEvent>> {
    let (Some(position), Some(name), Some(payload), Some(tags), Some(recorded_at)) =
        (row.position, row.name, row.payload, row.tags, row.recorded_at)
    else {
        return Ok(None);
    };
    let internal = |what: &str, error: &dyn std::fmt::Display| {
        Error::Internal(format!(
            "the stored {what} of position {position} do not decode: {error}"
        ))
    };
    let pairs: Vec<(String, String)> = serde_json::from_str(&tags).map_err(|error| internal("tags", &error))?;
    let metadata = |error: Error| internal("metadata", &error);
    let causation_id = row.causation_id.map(CommandId::new);
    Ok(Some(StoredEvent {
        position: Position::new(u64::try_from(position).map_err(|error| internal("position", &error))?),
        name: EventName::new(name).map_err(|error| internal("name", &error))?,
        tags: pairs
            .into_iter()
            .map(|(key, value)| Tag::new(key, value))
            .collect::<Result<_>>()
            .map_err(|error| internal("tags", &error))?,
        payload: merged(
            Payload::from_json(payload).map_err(|error| internal("payload", &error))?,
            row.personal.as_deref(),
        )
        .map_err(|error| internal("personal data", &error))?,
        metadata: Metadata {
            actor: row.actor.map(Actor::new).transpose().map_err(metadata)?,
            correlation: row.correlation.map(CorrelationId::new).transpose().map_err(metadata)?,
            causation: row
                .causation
                .map(|command| {
                    Ok(Causation {
                        command: CommandName::new(command)?,
                        id: causation_id,
                    })
                })
                .transpose()
                .map_err(metadata)?,
            trace: row.trace.map(TraceParent::new).transpose().map_err(metadata)?,
        },
        recorded_at: SystemTime::try_from(recorded_at).map_err(|error| internal("time", &error))?,
    }))
}

/// Returns `payload` with the personal data `personal` holds merged back, as [`personal_of`]
/// returned it.
///
/// # Errors
///
/// Returns an error if the personal data does not decode or merge.
pub(super) fn merged(payload: Payload, personal: Option<&str>) -> Result<Payload> {
    let rows = PersonalRow::parse(personal)?;
    if rows.is_empty() {
        return Ok(payload);
    }
    let (mut known, mut erased) = (Vec::new(), Vec::new());
    for PersonalRow { key, value, fields } in rows {
        match fields {
            Some(fields) => known.push(PersonalEntry {
                subject: Tag::new(key, value)?,
                fields: Payload::from_json(fields.get())?,
            }),
            None => erased.push(TagKey::new(key)?),
        }
    }
    merge(&payload, &known, &erased)
}

#[cfg(test)]
mod tests {
    use lamport_core::{ContextName, Criterion, Error, EventName, Position, Tag};
    use laravel::time::Timestamp;

    use super::{Row, selection, statement};
    use crate::postgres::statement::Bind;
    use crate::postgres::tables::ContextTables;

    fn tables() -> ContextTables {
        ContextTables::new(&ContextName::new("billing").unwrap()).unwrap()
    }

    fn criterion(names: &[&str], tags: &[(&str, &str)]) -> Criterion {
        Criterion {
            names: names.iter().map(|name| EventName::new(*name).unwrap()).collect(),
            tags: tags
                .iter()
                .map(|(key, value)| Tag::new(*key, *value).unwrap())
                .collect(),
        }
    }

    fn text(value: &str) -> Bind {
        Bind::Text(value.to_owned())
    }

    const HEAD: &str = r#"SELECT h.next_position AS head, e.position, e.name, e.payload::text, e.tags::text, e.actor, e.correlation, e.causation, e.causation_id, e.trace, e.recorded_at, CASE WHEN e.reference IS NULL THEN NULL ELSE (SELECT json_agg(json_build_array(p.subject_key, p.subject_value, p.fields))::text FROM "billing_personal" p WHERE p.reference = e.reference) END AS personal FROM "billing_head" h LEFT JOIN LATERAL ("#;
    const TAIL: &str = ") e ON true ORDER BY e.position";

    #[test]
    fn reading_everything_walks_the_events_in_order() {
        let read = statement(&tables(), &[], Position::new(3), Some(10));

        assert_eq!(
            read.sql,
            format!(
                r#"{HEAD}SELECT * FROM "billing_events" WHERE position >= $1::bigint ORDER BY position LIMIT $2::bigint{TAIL}"#
            )
        );
        assert_eq!(read.binds, [Bind::Integer(3), Bind::Integer(10)]);
        let unlimited = statement(&tables(), &[criterion(&[], &[])], Position::ZERO, None);
        assert_eq!(
            unlimited.sql,
            format!(r#"{HEAD}SELECT * FROM "billing_events" WHERE position >= $1::bigint ORDER BY position{TAIL}"#)
        );
    }

    #[test]
    fn a_tagged_criterion_starts_from_its_first_tag_and_requires_the_rest() {
        let read = statement(
            &tables(),
            &[criterion(
                &["CourseDefined", "StudentSubscribed"],
                &[("course", "c1"), ("student", "s1")],
            )],
            Position::ZERO,
            Some(5),
        );

        assert_eq!(
            read.sql,
            format!(
                "{HEAD}WITH matches AS MATERIALIZED (SELECT u.position FROM (\
                 (SELECT t.position FROM \"billing_tags\" t WHERE t.key = $3::text AND t.value = $4::text AND t.position >= $1::bigint \
                 AND EXISTS (SELECT 1 FROM \"billing_tags\" o WHERE o.position = t.position AND o.key = $5::text AND o.value = $6::text) \
                 AND EXISTS (SELECT 1 FROM \"billing_events\" n WHERE n.position = t.position AND n.name IN ($7::text, $8::text)) \
                 ORDER BY t.position LIMIT $2::bigint)\
                 ) u ORDER BY u.position LIMIT $2::bigint) \
                 SELECT v.* FROM matches m JOIN \"billing_events\" v ON v.position = m.position{TAIL}"
            )
        );
        assert_eq!(
            read.binds,
            [
                Bind::Integer(0),
                Bind::Integer(5),
                text("course"),
                text("c1"),
                text("student"),
                text("s1"),
                text("CourseDefined"),
                text("StudentSubscribed"),
            ]
        );
    }

    /// The other tests here give the whole SQL of ordinary criteria, which names no such table.
    #[test]
    #[cfg(feature = "personal-tags")]
    fn a_personal_tag_is_looked_up_among_the_personal_tags_and_each_position_found_once() {
        let mut first = criterion(&[], &[("course", "c1")]);
        first.tags.insert(0, Tag::personal("email", "ada@example.com").unwrap());
        let mut last = criterion(&[], &[("course", "c1")]);
        last.tags.push(Tag::personal("email", "ada@example.com").unwrap());
        let sql = |criterion| {
            let sql = statement(&tables(), &[criterion], Position::ZERO, None).sql;
            sql.split("FROM (")
                .nth(1)
                .unwrap()
                .split(") u ORDER")
                .next()
                .unwrap()
                .to_owned()
        };

        assert_eq!(
            sql(first),
            "(SELECT DISTINCT t.position FROM \"billing_personal_tags\" t WHERE t.key = $2::text AND t.value = $3::text AND t.position >= $1::bigint \
             AND EXISTS (SELECT 1 FROM \"billing_tags\" o WHERE o.position = t.position AND o.key = $4::text AND o.value = $5::text))"
        );
        assert_eq!(
            sql(last),
            "(SELECT t.position FROM \"billing_tags\" t WHERE t.key = $2::text AND t.value = $3::text AND t.position >= $1::bigint \
             AND EXISTS (SELECT 1 FROM \"billing_personal_tags\" o WHERE o.position = t.position AND o.key = $4::text AND o.value = $5::text))"
        );
    }

    #[test]
    fn criteria_without_tags_start_from_the_names_and_join_with_union() {
        let read = statement(
            &tables(),
            &[criterion(&["CourseDefined"], &[]), criterion(&[], &[("course", "c2")])],
            Position::new(7),
            None,
        );

        assert_eq!(
            read.sql,
            format!(
                "{HEAD}WITH matches AS MATERIALIZED (SELECT u.position FROM (\
                 (SELECT n.position FROM \"billing_events\" n WHERE n.name IN ($2::text) AND n.position >= $1::bigint) \
                 UNION (SELECT t.position FROM \"billing_tags\" t WHERE t.key = $3::text AND t.value = $4::text AND t.position >= $1::bigint)\
                 ) u ORDER BY u.position) \
                 SELECT v.* FROM matches m JOIN \"billing_events\" v ON v.position = m.position{TAIL}"
            )
        );
        assert_eq!(
            read.binds,
            [Bind::Integer(7), text("CourseDefined"), text("course"), text("c2")]
        );
    }

    /// Returns the row of an event without metadata, under the head 9.
    fn row(position: i64, name: &str, payload: &str, tags: &str) -> Row {
        Row {
            head: 9,
            position: Some(position),
            name: Some(name.to_owned()),
            payload: Some(payload.to_owned()),
            tags: Some(tags.to_owned()),
            recorded_at: Some(Timestamp::UNIX_EPOCH),
            ..Row::default()
        }
    }

    #[test]
    fn rows_decode_into_the_head_and_the_events_with_their_tags_in_order() {
        let selected = selection(vec![
            row(2, "A", r#"{"x": 1}"#, r#"[["course", "c1"], ["student", "s1"]]"#),
            row(4, "B", "{}", "[]"),
        ])
        .unwrap();

        assert_eq!(selected.head, Position::new(9));
        let event = &selected.events[0];
        assert_eq!(
            (event.position, event.name.as_str(), event.payload.as_json()),
            (Position::new(2), "A", r#"{"x": 1}"#)
        );
        assert_eq!(
            event.tags,
            [Tag::new("course", "c1").unwrap(), Tag::new("student", "s1").unwrap()]
        );
        assert_eq!(selected.events[1].position, Position::new(4));

        let nothing = selection(vec![Row {
            head: 3,
            ..Row::default()
        }])
        .unwrap();
        assert_eq!((nothing.head, nothing.events.len()), (Position::new(3), 0));
    }

    #[test]
    fn rows_that_do_not_decode_are_internal_errors() {
        assert_eq!(
            selection(Vec::new()),
            Err(Error::Internal("the context's head table has no row".to_owned()))
        );
        for (row, message) in [
            (row(0, "A", "{}", "{}"), "the stored tags of position 0 do not decode"),
            (
                Row {
                    trace: Some("a trace".to_owned()),
                    ..row(1, "A", "{}", "[]")
                },
                "the stored metadata of position 1 do not decode",
            ),
        ] {
            let Err(Error::Internal(found)) = selection(vec![row]) else {
                panic!("expected an internal error");
            };
            assert!(found.starts_with(message), "{found}");
        }
    }
}
