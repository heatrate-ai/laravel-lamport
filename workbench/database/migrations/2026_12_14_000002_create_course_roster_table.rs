use laravel::db::Transaction;

/// The course roster: each course's subscribed students, kept by the `CourseRoster` processor.
///
/// # Errors
///
/// Fails if the database does, such as when the table exists.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("course_roster", |table| {
            table.id();
            table.string("course");
            table.string("student");

            table.unique(["course", "student"]);
        })
        .await
}
