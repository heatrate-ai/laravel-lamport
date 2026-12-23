//! Erasing a subject's personal data, from the application.

use lamport_core::{Metadata, Result, Tag};

use crate::execute::{Running, running};

/// Erases the personal data of `subject` in every declared context, and returns how many events'
/// and durable commands' data it erased.
///
/// The events stay, with their other fields and their tags, and the subject's personal fields
/// read as [`Personal::Erased`](crate::Personal::Erased) from then on. A durable command that has
/// not finished settles as dead, with a dead letter, when a worker claims it. In each context that held
/// some of the subject's data, every snapshot is deleted and a
/// [`PersonalDataErased`](crate::PersonalDataErased) tagged with the subject is appended, under
/// the current [`actor`](crate::actor()), so processors can delete their copies. Erasing again
/// erases only data written since, and appends nothing when there is none. The subject is a tag,
/// such as `student=42`: an identifier, never the personal value itself. Only data kept under
/// exactly that key and value is erased, so erase each key that names the person. See
/// [`Store::erase`](crate::Store::erase).
///
/// In an HTTP request, the route says who's asking, with the middleware
/// [`Record`](crate::http::Record) or [`Anonymous`](crate::http::Anonymous), as for
/// [`execute`](crate::execute). On a route with neither, nothing is erased, as in a job such a
/// request dispatched. A console command, a scheduled task, and a worker are not asked.
///
/// # Examples
///
/// ```no_run
/// # async fn example() -> lamport::Result<()> {
/// let erased = lamport::erase(lamport::Tag::new("student", "42")?).await?;
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns [`Error::Unsupported`](crate::Error::Unsupported) outside an application's context, or
/// in a request that none of Lamport's route middleware recorded,
/// [`Error::Invalid`](crate::Error::Invalid) without Lamport's config, and
/// [`Error::Storage`](crate::Error::Storage) if the database fails.
pub async fn erase(subject: Tag) -> Result<u64> {
    crate::http::asked()?;
    let Running { store, .. } = running(None).await?;
    let metadata = Metadata {
        actor: crate::actor(),
        correlation: crate::actor::correlation(),
        causation: None,
        trace: None,
    };
    store.erase(&subject, &metadata).await
}
