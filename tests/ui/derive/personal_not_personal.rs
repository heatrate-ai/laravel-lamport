#[derive(lamport::Event)]
struct StudentRegistered {
    #[tag]
    student: String,
    #[personal(subject = "student")]
    email: String,
}

fn main() {}
