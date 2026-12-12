#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
#[lamport(nmae = "CourseDefined")]
struct CourseDefined {
    #[tag]
    course: String,
}

#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
struct CourseRenamed {
    #[tag(name = "course")]
    course: String,
}

fn main() {}
