#[lamport::command]
struct Register {
    student: String,
    #[personal(subject = "learner")]
    email: lamport::Personal<String>,
}

impl lamport::Decider for Register {
    const NAME: &'static str = "Register";
    type State = ();
    type Rejection = String;
    fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
    fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
    fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
}

fn main() {}
