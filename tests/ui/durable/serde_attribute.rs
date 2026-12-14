#[derive(serde::Deserialize, lamport::Command)]
struct Subscribe {
    #[serde(default)]
    course: String,
}

impl lamport::Decider for Subscribe {
    const NAME: &'static str = "Subscribe";
    type State = ();
    type Rejection = String;
    fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
    fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
    fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
}

fn main() {}
