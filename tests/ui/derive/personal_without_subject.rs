#[derive(lamport::Event)]
struct StudentRegistered {
    #[tag]
    student: String,
    #[personal]
    email: lamport::Personal<String>,
}

fn main() {}
