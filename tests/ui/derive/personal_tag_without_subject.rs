#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(personal)]
    email: lamport::Personal<String>,
}

fn main() {}
