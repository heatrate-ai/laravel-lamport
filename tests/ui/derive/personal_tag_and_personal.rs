#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(personal, subject = "student")]
    #[personal(subject = "student")]
    email: lamport::Personal<String>,
}

fn main() {}
