#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(personal, subject = "learner")]
    email: lamport::Personal<String>,
}

fn main() {}
