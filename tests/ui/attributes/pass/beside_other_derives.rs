//! The attributes derive `Debug` and `Clone` with Lamport's own derive, and leave the rest to
//! the application: here `PartialEq`, `Eq`, and `Hash`, with `#[tag]` and `#[lamport(..)]`.

use std::collections::HashSet;

#[lamport::event]
#[derive(PartialEq, Eq, Hash)]
#[lamport(name = "CourseOpened")]
struct CourseDefined {
    #[tag]
    course: String,
    #[lamport(rename = "capacity")]
    seats: u32,
    waitlist: Option<u32>,
}

#[lamport::event]
struct RegistrationClosed;

#[lamport::command]
#[derive(PartialEq)]
struct Subscribe {
    course: String,
    #[lamport(default)]
    notify: bool,
}

impl lamport::Command for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = ();
    type Rejection = String;
    fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
    fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
    fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
}

#[lamport::command]
struct Close;

impl lamport::Command for Close {
    const NAME: &'static str = "Close";
    type State = ();
    type Rejection = String;
    fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
    fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
    fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
}

fn durable<C: lamport::DurableCommand + Clone + std::fmt::Debug>(command: &C) -> C {
    command.clone()
}

fn main() {
    use lamport::Event;

    let defined = CourseDefined { course: "rust-101".into(), seats: 2, waitlist: None };
    assert_eq!(defined.clone(), defined);
    assert_eq!(HashSet::from([defined.clone()]).len(), 1);
    assert_eq!(format!("{defined:?}"), r#"CourseDefined { course: "rust-101", seats: 2, waitlist: None }"#);
    assert_eq!(CourseDefined::NAME, "CourseOpened");
    assert_eq!(defined.encode().unwrap().as_json(), r#"{"course":"rust-101","capacity":2,"waitlist":null}"#);
    assert_eq!(format!("{:?}", RegistrationClosed.clone()), "RegistrationClosed");

    let subscribe = Subscribe { course: "rust-101".into(), notify: true };
    assert_eq!(durable(&subscribe), subscribe);
    assert_eq!(format!("{:?}", durable(&Close)), "Close");
}
