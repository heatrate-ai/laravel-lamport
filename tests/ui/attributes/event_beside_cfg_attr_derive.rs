#[lamport::event]
#[cfg_attr(all(), derive(PartialEq, Debug))]
struct CourseDefined {
    course: String,
}

fn main() {}
