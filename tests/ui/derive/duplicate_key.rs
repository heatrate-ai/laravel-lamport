#[derive(lamport::Event)]
struct CourseDefined {
    capacity: u32,
    #[lamport(rename = "capacity")]
    seats: u32,
}

fn main() {}
