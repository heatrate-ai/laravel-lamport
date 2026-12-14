#[derive(Clone)]
#[lamport::event]
struct CourseDefined {
    course: String,
}

fn main() {}
