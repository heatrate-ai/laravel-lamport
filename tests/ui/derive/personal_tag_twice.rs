#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(personal, subject = "student")]
    #[tag(key = "address")]
    email: lamport::Personal<String>,
}

fn main() {}
