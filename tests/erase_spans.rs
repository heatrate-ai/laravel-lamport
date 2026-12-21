//! What the span of an erase says: the key of the subject, and how much it erased, never who.

use lamport::{Append, ContextName, NewEvent, Personal, Store, Tag};
use laravel::testing::prelude::*;

use crate::traces::{attribute, exported, in_memory, named};

/// A student registered with an email.
#[lamport::event]
struct Registered {
    #[tag]
    student: String,
    #[personal(subject = "student")]
    email: Personal<String>,
}

#[laravel::test(app = in_memory)]
async fn an_erase_says_whose_kind_of_data_and_how_much_but_not_whose(app: Application) {
    let _logs = app.init_logging().expect("the logger installs");
    let registered = Registered {
        student: "ada".to_owned(),
        email: "ada@example.com".to_owned().into(),
    };
    let append = Append {
        events: vec![NewEvent::from_event(&registered).unwrap(); 2],
        ..Append::default()
    };
    let store = app.resolve::<Store>().await;
    store.append(&ContextName::default(), &append).await.unwrap();

    lamport::erase(Tag::new("student", "ada").unwrap()).await.unwrap();

    let spans = exported();
    let erased: Vec<_> = named(&spans, "lamport.erase")
        .iter()
        .map(|span| ["subject", "erased"].map(|key| attribute(span, key).map(|value| value.as_str().into_owned())))
        .collect();
    assert_eq!(erased, [[Some("student".to_owned()), Some("2".to_owned())]]);
    assert!(!format!("{spans:?}").contains("ada"), "{spans:?}");
}
