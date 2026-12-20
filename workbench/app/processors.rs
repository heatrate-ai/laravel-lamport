//! The event processors that keep the workbench's read models.

use lamport::{Criterion, Event, EventName, Processor, StoredEvent};
use laravel::db::{self, values};

use crate::workbench::events::StudentSubscribed;

/// Keeps the table `course_roster` from the `StudentSubscribed` events.
///
/// Queue workers apply new subscriptions every few seconds: `cargo workbench queue:work`.
/// `cargo workbench lamport:replay CourseRoster` empties the table and builds it again.
///
/// Each row belongs to one course, so a subscription that fails holds up only its course's later
/// ones: `cargo workbench lamport:parked` lists it.
pub struct CourseRoster;

impl Processor for CourseRoster {
    const NAME: &'static str = "CourseRoster";
    const PARK_BY: Option<&'static str> = Some("course");

    fn criteria(&self) -> lamport::Result<Vec<Criterion>> {
        Ok(vec![Criterion {
            names: vec![EventName::new(StudentSubscribed::NAME)?],
            tags: Vec::new(),
        }])
    }

    async fn apply(&self, event: &StoredEvent) -> laravel::Result<()> {
        if let Some(subscribed) = event.decode::<StudentSubscribed>()? {
            db::table("course_roster")
                .insert(values! { course: subscribed.course, student: subscribed.student })
                .await?;
        }
        Ok(())
    }

    async fn reset(&self) -> laravel::Result<()> {
        db::table("course_roster").delete().await?;
        Ok(())
    }
}
