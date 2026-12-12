#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
#[lamport(name = "CourseDefined")]
#[lamport(name = "CourseCreated")]
struct CourseDefined {}

fn main() {}
