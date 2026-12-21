#[derive(lamport::Event)]
struct EmailRegistered {
    #[tag]
    student: String,
    #[tag(personal, subject = "student")]
    email: String,
}

fn main() {}
