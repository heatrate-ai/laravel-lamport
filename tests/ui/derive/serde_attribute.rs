#[derive(serde::Serialize, serde::Deserialize, lamport::Event)]
struct CourseDefined {
    course: String,
    #[serde(rename = "seats")]
    capacity: u32,
}

fn main() {}
