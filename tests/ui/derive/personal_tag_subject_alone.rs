#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(subject = "student")]
    email: lamport::Personal<String>,
}

fn main() {}
