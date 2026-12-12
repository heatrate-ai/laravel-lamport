#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
enum CourseEvent {
    Defined { course: String },
}

fn main() {}
