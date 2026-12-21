//! Erasing a subject's personal data from an application: `lamport::erase` and `lamport:erase`.

use lamport::{Append, ContextName, Event, NewEvent, Personal, PersonalDataErased, Position, Store, StoredEvent, Tag};
use laravel::testing::prelude::*;

use crate::submit::in_memory;

/// A student registered, with their email as personal data.
#[lamport::event]
pub struct Registered {
    #[tag]
    pub student: String,
    #[personal(subject = "student")]
    pub email: Personal<String>,
}

/// Appends Ada's registration to the default context of `app`'s store.
pub async fn ada_registered(app: &Application) {
    let registered = Registered {
        student: "ada".to_owned(),
        email: "ada@example.com".to_owned().into(),
    };
    let append = Append {
        events: vec![NewEvent::from_event(&registered).unwrap()],
        ..Append::default()
    };
    app.resolve::<Store>()
        .await
        .append(&ContextName::default(), &append)
        .await
        .unwrap();
}

/// Returns the default context's events of `app`'s store.
pub async fn events(app: &Application) -> Vec<StoredEvent> {
    app.resolve::<Store>()
        .await
        .read(&ContextName::default(), &[], Position::ZERO, None)
        .await
        .unwrap()
        .events
}

#[laravel::test(app = in_memory)]
async fn lamport_erase_erases_a_subject_in_every_context(app: Application) {
    ada_registered(&app).await;

    let erased = lamport::erase(Tag::new("student", "ada").unwrap()).await;

    let events = events(&app).await;
    assert_eq!(erased, Ok(1));
    let email = events
        .first()
        .and_then(|event| event.decode::<Registered>().unwrap())
        .map(|registered| registered.email);
    assert_eq!(email, Some(Personal::Erased));
    assert_eq!(
        events.last().map(|event| event.name.as_str()),
        Some(PersonalDataErased::NAME)
    );
}

#[laravel::test(app = in_memory)]
async fn the_erase_command_refuses_the_memory_store(app: Application) {
    app.command("lamport:erase student ada")
        .await
        .assert_failed()
        .assert_error_output_contains("`lamport:erase` needs the PostgreSQL store");
}

mod slow {
    use laravel::testing::prelude::*;

    use crate::submit::slow::on_postgres;

    #[laravel::test(app = on_postgres)]
    async fn the_erase_command_erases_a_subject_and_says_so(app: Application) {
        super::ada_registered(&app).await;

        let first = app.command("lamport:erase student ada").await;
        let second = app.command("lamport:erase student ada").await;

        first
            .assert_successful()
            .assert_error_output_contains("Erased the personal data of `student=ada` in 1 event or command.");
        second
            .assert_successful()
            .assert_output_contains("`student=ada` has no personal data left to erase.");
        assert_eq!(super::events(&app).await.len(), 2, "one erasure is appended");
    }
}
