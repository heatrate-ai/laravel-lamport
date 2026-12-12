#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
#[lamport(name = "")]
struct Unnamed {}

#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
#[lamport(name = "Course\nDefined")]
struct CourseDefined {}

#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
struct CourseRenamed {
    #[tag(key = "")]
    course: String,
}

fn main() {}
