#[derive(lamport::Event)]
struct StudentRegistered {
    #[tag]
    student: String,
    #[tag]
    #[personal(subject = "student")]
    email: lamport::Personal<String>,
}

fn main() {}
