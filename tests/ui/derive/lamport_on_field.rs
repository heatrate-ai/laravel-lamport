#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
struct CourseDefined {
    #[lamport(name = "course")]
    course: String,
}

fn main() {}
