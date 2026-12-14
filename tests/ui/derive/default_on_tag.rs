#[derive(lamport::Event)]
struct StudentSubscribed {
    #[tag]
    #[lamport(default)]
    course: String,
}

fn main() {}
