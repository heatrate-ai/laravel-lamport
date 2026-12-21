//! Erasing a subject's personal data in a context.

use lamport_core::{Append, ContextName, Limits, Metadata, NewEvent, PersonalDataErased, Result, Tag};
use laravel::db::Transaction;

use super::append::{HeadLock, decided, lock_head};
use super::statement::{Statement, connection, storage};
use super::tables::ContextTables;

/// Erases the personal data of `subject` in a context, and returns how many events' and
/// commands' data.
///
/// The subject's rows keep their reference and lose their fields, so a read tells erased data
/// from lost data. If any were erased, the erasure is recorded, every snapshot of the context is
/// deleted, since a state can hold the data of people its criteria don't name, and
/// [`PersonalDataErased`] is appended with `metadata`.
///
/// Beside the events, all of it is one transaction, which locks the head first: an append either
/// committed before, and its data is erased, or comes after the event.
///
/// On another connection, the data is erased and the erasure recorded there first. An append that
/// wrote its data after that can still come before the event, so once the event is appended, the
/// erase looks again, until it finds nothing new. One that fails on the way is finished by the
/// next. Either can append the event more than once.
///
/// # Errors
///
/// Returns [`lamport_core::Error::Storage`] if the database fails.
pub(crate) async fn erase(
    tables: &ContextTables,
    subject: &Tag,
    metadata: &Metadata,
    limits: Limits,
    notify: Option<&ContextName>,
) -> Result<u64> {
    let erasing = Erasing {
        tables,
        subject,
        metadata,
        limits,
        notify,
    };
    let error = |error: laravel::Error| {
        error
            .downcast_ref::<lamport_core::Error>()
            .cloned()
            .unwrap_or_else(|| storage(error))
    };
    let Some(name) = tables.personal_apart() else {
        return connection(tables)?
            .transaction(async |tx| {
                lock_head(tx, tables, HeadLock::Erase).await?;
                let erased = erasing.clear(tx).await?;
                if let Some(recorded) = erasing.pending(tx).await? {
                    erasing.announce(tx).await?;
                    erasing.announced(tx, recorded).await?;
                }
                Ok(erased)
            })
            .await
            .map_err(error);
    };
    let personal = laravel::db::connection(name).map_err(storage)?;
    let mut erased = 0;
    loop {
        let (cleared, pending) = personal
            .transaction(async |tx| Ok((erasing.clear(tx).await?, erasing.pending(tx).await?)))
            .await
            .map_err(error)?;
        erased += cleared;
        let Some(recorded) = pending else {
            return Ok(erased);
        };
        connection(tables)?
            .transaction(async |tx| {
                lock_head(tx, tables, HeadLock::Erase).await?;
                Ok(erasing.announce(tx).await?)
            })
            .await
            .map_err(error)?;
        personal
            .transaction(async |tx| Ok(erasing.announced(tx, recorded).await?))
            .await
            .map_err(error)?;
    }
}

/// When an erasure was recorded, in microseconds since 1970, which is as exact as PostgreSQL keeps it.
const ERASED_AT: &str = "(extract(epoch FROM erased_at) * 1000000)::bigint";

/// The erasing of a subject in a context, whose event is appended with `metadata`.
struct Erasing<'a> {
    tables: &'a ContextTables,
    subject: &'a Tag,
    metadata: &'a Metadata,
    limits: Limits,
    notify: Option<&'a ContextName>,
}

impl Erasing<'_> {
    /// Binds the subject and returns the condition that a row is the subject's.
    fn subject(&self, statement: &mut Statement) -> String {
        let key = statement.text(self.subject.key.as_str());
        let value = statement.text(self.subject.value.as_str());
        format!("subject_key = {key} AND subject_value = {value}")
    }

    /// Clears the fields of the subject's rows that still have them, records the erasure if
    /// there were any, and returns how many.
    ///
    /// Beside the events, the same statement deletes the subject's personal tags: an append
    /// writes both at once, so one snapshot sees both or neither, and never frees a value that is
    /// still stored.
    ///
    /// # Errors
    ///
    /// Returns [`lamport_core::Error::Storage`] if the database fails.
    async fn clear(&self, tx: &mut Transaction<'_>) -> Result<u64> {
        let mut clear = Statement::default();
        let subject = self.subject(&mut clear);
        let untag = match self.tables.personal_apart() {
            Some(_) => String::new(),
            None => format!(
                r#"WITH t AS (DELETE FROM "{}" WHERE {subject}) "#,
                self.tables.personal_tags
            ),
        };
        clear.sql = format!(
            r#"{untag}UPDATE "{}" SET fields = NULL WHERE {subject} AND fields IS NOT NULL"#,
            self.tables.personal
        );
        let erased = clear.within(tx).statement().await.map_err(storage)?.rows_affected();
        if erased > 0 {
            let mut record = Statement::default();
            let (key, value) = (
                record.text(self.subject.key.as_str()),
                record.text(self.subject.value.as_str()),
            );
            let at = record.timestamp(laravel::now());
            record.sql = format!(
                r#"INSERT INTO "{}" (subject_key, subject_value, erased_at) VALUES ({key}, {value}, {at}) ON CONFLICT (subject_key, subject_value) DO UPDATE SET erased_at = excluded.erased_at, announced_at = NULL"#,
                self.tables.erasures
            );
            record.within(tx).statement().await.map_err(storage)?;
        }
        Ok(erased)
    }

    /// Returns when the subject was erased, as [`ERASED_AT`], if the event of that erasure is not
    /// appended yet.
    ///
    /// # Errors
    ///
    /// Returns [`lamport_core::Error::Storage`] if the database fails.
    async fn pending(&self, tx: &mut Transaction<'_>) -> Result<Option<i64>> {
        let mut pending = Statement::default();
        let subject = self.subject(&mut pending);
        pending.sql = format!(
            r#"SELECT {ERASED_AT} FROM "{}" WHERE {subject} AND announced_at IS NULL"#,
            self.tables.erasures
        );
        pending.within(tx).scalar::<i64>().await.map_err(storage)
    }

    /// Deletes every snapshot of the context and appends [`PersonalDataErased`], under the lock of
    /// the head that keeps snapshots of older states from being written meanwhile.
    ///
    /// # Errors
    ///
    /// Returns [`lamport_core::Error::Storage`] if the database fails, and the errors of
    /// `decide`, which an erasure without a condition or identifier never meets.
    async fn announce(&self, tx: &mut Transaction<'_>) -> Result<()> {
        Statement {
            sql: format!(r#"DELETE FROM "{}""#, self.tables.snapshots),
            binds: Vec::new(),
        }
        .within(tx)
        .statement()
        .await
        .map_err(storage)?;
        let append = Append {
            events: vec![NewEvent::from_event(&PersonalDataErased {
                subject: self.subject.clone(),
            })?],
            metadata: self.metadata.clone(),
            ..Append::default()
        };
        decided(tx, self.tables, &append, &[None], self.limits, self.notify).await?;
        Ok(())
    }

    /// Records that the event of the erasure `recorded` at that time is appended, unless a newer
    /// one, whose event is not, replaced it.
    ///
    /// # Errors
    ///
    /// Returns [`lamport_core::Error::Storage`] if the database fails.
    async fn announced(&self, tx: &mut Transaction<'_>, recorded: i64) -> Result<()> {
        let mut announced = Statement::default();
        let at = announced.timestamp(laravel::now());
        let recorded = announced.integer(recorded);
        let subject = self.subject(&mut announced);
        announced.sql = format!(
            r#"UPDATE "{}" SET announced_at = {at} WHERE {subject} AND {ERASED_AT} = {recorded}"#,
            self.tables.erasures
        );
        announced.within(tx).statement().await.map_err(storage)?;
        Ok(())
    }
}
