#[derive(lamport::Event)]
struct StudentRegistered {
    #[tag]
    student: String,
    #[personal(subject = "teacher")]
    email: lamport::Personal<String>,
}

fn main() {}
