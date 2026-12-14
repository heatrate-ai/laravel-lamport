struct Room {
    floor: i8,
}

#[derive(lamport::Event)]
struct CourseDefined {
    course: String,
    room: Room,
}

fn main() {}
